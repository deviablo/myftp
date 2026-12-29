//! Files on an SFTP server as streams. Many requests are on their way at once, or far-away servers would be slow.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll};

use futures_util::stream::{FuturesOrdered, Stream};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::rawsession::PendingWrite;
use russh_sftp::client::RawSftpSession;
use russh_sftp::protocol::{SftpHandle, StatusCode};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Every server must manage this much in one go.
const PIECE: u32 = 32 * 1024;
const AT_ONCE: usize = 32;

type Piece = Pin<Box<dyn Future<Output = (u32, Result<Vec<u8>, SftpError>)> + Send>>;

pub(crate) struct Reader {
    sftp: Arc<RawSftpSession>,
    handle: SftpHandle,
    piece: u32,
    /// How far everything has been handed on.
    at: u64,
    /// How far it was asked for.
    asked: u64,
    coming: FuturesOrdered<Piece>,
    ready: Vec<u8>,
    given: usize,
    end: bool,
}

impl Reader {
    pub fn new(sftp: Arc<RawSftpSession>, handle: SftpHandle, offset: u64, limit: Option<u64>) -> Reader {
        let piece = limit.map_or(PIECE, |l| u32::try_from(l).unwrap_or(PIECE).clamp(1, PIECE));
        Reader { sftp, handle, piece, at: offset, asked: offset, coming: FuturesOrdered::new(), ready: Vec::new(), given: 0, end: false }
    }
}

impl AsyncRead for Reader {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let me = &mut *self;
        while me.given == me.ready.len() {
            if me.end {
                return Poll::Ready(Ok(()));
            }
            while me.coming.len() < AT_ONCE {
                let (sftp, handle, at, len) = (me.sftp.clone(), me.handle.clone(), me.asked, me.piece);
                me.coming.push_back(Box::pin(async move { (len, sftp.read(handle, at, len).await.map(|d| d.data)) }));
                me.asked += u64::from(len);
            }
            let (len, data) = ready!(Pin::new(&mut me.coming).poll_next(cx)).expect("some are on their way");
            match data {
                Ok(data) if data.len() > len as usize => return Poll::Ready(Err(io::Error::other("more data than asked for"))),
                Ok(data) if !data.is_empty() => {
                    me.at += data.len() as u64;
                    if data.len() < len as usize {
                        // The others were asked for with a gap before them.
                        me.coming = FuturesOrdered::new();
                        me.asked = me.at;
                    }
                    (me.ready, me.given) = (data, 0);
                }
                Ok(_) => me.end = true,
                Err(SftpError::Status(s)) if s.status_code == StatusCode::Eof => me.end = true,
                Err(e) => return Poll::Ready(Err(plain(e))),
            }
        }
        let n = buf.remaining().min(me.ready.len() - me.given);
        buf.put_slice(&me.ready[me.given..me.given + n]);
        me.given += n;
        Poll::Ready(Ok(()))
    }
}

pub(crate) struct Writer {
    sftp: Arc<RawSftpSession>,
    handle: SftpHandle,
    piece: usize,
    at: u64,
    /// Up to here everything has arrived.
    confirmed: u64,
    /// With the place where each one ends.
    unanswered: VecDeque<(u64, PendingWrite)>,
}

impl Writer {
    pub fn new(sftp: Arc<RawSftpSession>, handle: SftpHandle, offset: u64, limit: Option<u64>) -> Writer {
        let piece = limit.map_or(PIECE as usize, |l| usize::try_from(l).unwrap_or(usize::MAX).clamp(1, PIECE as usize));
        Writer { sftp, handle, piece, at: offset, confirmed: offset, unanswered: VecDeque::new() }
    }

    fn oldest(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Some((end, first)) = self.unanswered.front_mut() else { return Poll::Ready(Ok(())) };
        let (end, result) = (*end, ready!(Pin::new(first).poll(cx)));
        self.unanswered.pop_front();
        if let Err(e) = result {
            // Whatever is confirmed after this lies behind a hole.
            self.unanswered.clear();
            return Poll::Ready(Err(plain(e)));
        }
        self.confirmed = end;
        Poll::Ready(Ok(()))
    }

    /// Also counts the answers that have come in but were not looked at yet.
    pub fn confirmed(&mut self) -> u64 {
        let mut cx = Context::from_waker(std::task::Waker::noop());
        while !self.unanswered.is_empty() && matches!(self.oldest(&mut cx), Poll::Ready(Ok(()))) {}
        self.confirmed
    }
}

impl AsyncWrite for Writer {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        if self.unanswered.len() >= AT_ONCE {
            ready!(self.oldest(cx))?;
        }
        let n = data.len().min(self.piece);
        let request = self.sftp.write_nowait(self.handle.as_bytes(), self.at, &data[..n]).map_err(plain)?;
        self.at += n as u64;
        let end = self.at;
        self.unanswered.push_back((end, request));
        Poll::Ready(Ok(n))
    }

    /// Waits for every last answer. Without that, a full disk would go unnoticed.
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while !self.unanswered.is_empty() {
            ready!(self.oldest(cx))?;
        }
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

/// Only the words of the server, which tell what is wrong.
fn plain(e: SftpError) -> io::Error {
    match e {
        SftpError::Status(s) if s.status_code == StatusCode::PermissionDenied => io::Error::other("permission denied"),
        SftpError::Status(s) => io::Error::other(s.error_message),
        SftpError::Timeout => io::ErrorKind::TimedOut.into(),
        e => io::Error::other(e.to_string()),
    }
}
