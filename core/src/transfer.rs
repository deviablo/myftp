//! Moves single files so that an interruption never leaves half a file in the place of a whole one.
//!
//! The new file first grows under another name next to its destination and takes its place when it is complete.
//! After a lost connection the transfer goes on where it was. The same [`Upload`] or [`Download`] can be run again
//! after an error or after cancelling, and also goes on; `discard` clears away what is left if that is not wanted.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use tokio::fs;
use tokio::io::{AsyncSeekExt, AsyncWrite, AsyncWriteExt};

use crate::path::{join, name, parent};
use crate::{Connector, Entry, Error, Kind, Progress, Remote, Result};

/// A connection that comes back.
pub struct Line {
    connector: Arc<Connector>,
    remote: Option<Box<dyn Remote>>,
    pauses: Vec<Duration>,
    lost: Arc<AtomicBool>,
}

impl Line {
    pub fn new(connector: Arc<Connector>) -> Line {
        Line { connector, remote: None, pauses: [1, 2, 5, 10, 20].map(Duration::from_secs).into(), lost: Arc::default() }
    }

    /// How long to wait before each new attempt. The count starts over whenever something got through.
    pub fn with_pauses(mut self, pauses: Vec<Duration>) -> Line {
        self.pauses = pauses;
        self
    }

    /// The open connection, or a new one.
    pub async fn remote(&mut self) -> Result<&mut dyn Remote> {
        if self.remote.as_ref().is_some_and(|r| r.is_broken()) {
            self.remote = None;
        }
        if self.remote.is_none() {
            self.remote = Some(self.connector.connect().await?);
            self.lost.store(false, Ordering::Relaxed);
        }
        Ok(self.remote.as_mut().expect("just set").as_mut())
    }

    /// Is `true` while the connection is gone and the line tries to get it back.
    pub(crate) fn lost(&self) -> Arc<AtomicBool> {
        self.lost.clone()
    }

    pub(crate) fn is_open(&self) -> bool {
        self.remote.is_some()
    }

    /// Forgets a dead connection.
    pub(crate) fn hang_up(&mut self) {
        self.remote = None;
    }

    pub async fn close(&mut self) {
        if let Some(mut remote) = self.remote.take() {
            remote.close().await;
        }
    }

    pub(crate) async fn persist(&mut self, work: &mut dyn Work, progress: &Progress) -> Result<()> {
        let result = self.keep_trying(work, progress).await;
        self.lost.store(false, Ordering::Relaxed);
        result
    }

    /// Repeats `work` over fresh connections until it is done, refused, or nothing gets through any more.
    async fn keep_trying(&mut self, work: &mut dyn Work, progress: &Progress) -> Result<()> {
        let mut failures = 0;
        let mut farthest = progress.done();
        loop {
            if progress.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let connected = tokio::select! {
                _ = progress.cancelled() => return Err(Error::Cancelled),
                r = self.remote() => r,
            };
            let result = match connected {
                Ok(remote) => work.attempt(remote, progress).await,
                Err(e) => Err(e),
            };
            let error = match result {
                Err(e) if e.is_transient() => e,
                result => return result,
            };
            self.remote = None;
            if progress.done() > farthest {
                farthest = progress.done();
                failures = 0;
            }
            let Some(pause) = self.pauses.get(failures) else { return Err(error) };
            self.lost.store(true, Ordering::Relaxed);
            tokio::select! {
                _ = progress.cancelled() => return Err(Error::Cancelled),
                _ = tokio::time::sleep(*pause) => {}
            }
            failures += 1;
        }
    }
}

#[async_trait::async_trait]
pub(crate) trait Work: Send {
    async fn attempt(&mut self, remote: &mut dyn Remote, progress: &Progress) -> Result<()>;
}

/// Tells whether a file is still the one we started with.
pub(crate) type Stamp = (Option<u64>, Option<SystemTime>);

/// The name a file has while it is growing. The dot hides it, and web servers do not hand such files out as pages.
pub(crate) fn growing_name(name: &str) -> String {
    let mut random = [0; 4];
    aws_lc_rs::rand::fill(&mut random).expect("the system has random numbers");
    // Names are limited to 255 bytes.
    let mut end = name.len().min(200);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!(".{}.myftp-{:08x}", &name[..end], u32::from_be_bytes(random))
}

pub struct Upload {
    source: PathBuf,
    dest: String,
    overwrite: bool,
    stamp: Option<Stamp>,
    /// Where the file really goes; differs from `dest` if that is a link.
    target: Option<String>,
    growing: String,
    /// What is under the growing name can be continued.
    started: bool,
    /// Up to here it has certainly no holes.
    sure: u64,
    /// Something of ours may be on the server under the growing name, whether it is of use or not.
    left: bool,
    /// The growing file was complete and about to take its place.
    placing: bool,
    /// Write straight to the destination, because the server allows nothing else.
    direct: bool,
    /// The destination itself was written to and is not complete.
    torn: bool,
    /// Replace the destination only as long as it is this one.
    only: Option<Stamp>,
    /// The old file is out of the way under this name at the moment.
    aside: Option<String>,
    /// Permissions of the file that is being replaced.
    mode: Option<u32>,
}

impl Upload {
    /// Without `overwrite`, an existing file leads to [`Error::Exists`].
    pub fn new(source: impl Into<PathBuf>, dest: impl Into<String>, overwrite: bool) -> Upload {
        let dest = dest.into();
        let growing = join(parent(&dest), &growing_name(name(&dest)));
        Upload { source: source.into(), dest, overwrite, stamp: None, target: None, growing, started: false, sure: 0, left: false, placing: false, direct: false, torn: false, only: None, aside: None, mode: None }
    }

    /// Fails with [`Error::ChangedOnServer`] if somebody else has changed the destination since it was like this.
    pub(crate) fn only_replacing(&mut self, stamp: Option<Stamp>) {
        self.only = stamp;
    }

    pub async fn run(&mut self, line: &mut Line, progress: &Progress) -> Result<()> {
        let result = line.persist(self, progress).await;
        match (result, &self.aside) {
            (Err(cause), Some(aside)) => Err(Error::LeftAside { path: aside.clone(), cause: Box::new(cause) }),
            (Err(cause), None) if self.torn => Err(Error::LeftTorn { cause: Box::new(cause) }),
            (result, _) => result,
        }
    }

    /// Whether `discard` has something to do.
    pub fn has_leftovers(&self) -> bool {
        self.left || self.aside.is_some()
    }

    /// The user has decided to replace the file that was in the way.
    pub(crate) fn overwrite(&mut self) {
        (self.overwrite, self.target) = (true, None);
    }

    /// Removes the unfinished file from the server.
    pub async fn discard(&mut self, line: &mut Line) -> Result<()> {
        if line.remote.is_some() && line.remote().await?.keep_alive().await.is_err() {
            line.remote = None;
        }
        let remote = line.remote().await?;
        if let (Some(aside), Some(target)) = (self.aside.clone(), self.target.clone()) {
            if !exists(remote, &target).await? {
                remote.rename(&aside, &target).await?;
            }
            self.aside = None;
        }
        if self.left {
            match remote.remove_file(&self.growing).await {
                Ok(()) => {}
                // The answer to a deletion of something that is not there varies a lot.
                Err(e) if e.is_transient() || exists(remote, &self.growing).await? => return Err(e),
                Err(_) => {}
            }
        }
        (self.started, self.left, self.placing) = (false, false, false);
        Ok(())
    }

    /// Finds out what is at the destination.
    async fn look(&mut self, remote: &mut dyn Remote) -> Result<String> {
        if let Some(target) = &self.target {
            return Ok(target.clone());
        }
        let target = match remote.stat(&self.dest).await {
            Err(Error::NotFound) => self.dest.clone(),
            Err(e) => return Err(e),
            Ok(_) if !self.overwrite => return Err(Error::Exists),
            Ok(Entry { kind: Kind::Folder, .. }) => return Err(Error::Exists),
            Ok(entry) => {
                self.mode = entry.mode;
                if entry.link.is_none() {
                    self.dest.clone()
                } else if let Some(target) = remote.resolve(&self.dest).await? {
                    // Taking the place of the link would cut it off from its file.
                    self.growing = join(parent(&target), name(&self.growing));
                    target
                } else {
                    self.direct = true;
                    self.dest.clone()
                }
            }
        };
        self.target = Some(target.clone());
        Ok(target)
    }

    async fn send(&self, remote: &mut dyn Remote, to: &str, offset: u64, progress: &Progress) -> Result<()> {
        let mut file = fs::File::open(&self.source).await.map_err(Error::local)?;
        file.seek(std::io::SeekFrom::Start(offset)).await.map_err(Error::local)?;
        remote.write(to, offset, &mut file, progress).await
    }

    /// Compares what arrived with what was sent, and the source with what it was.
    async fn verify(&mut self, remote: &mut dyn Remote, path: &str, length: u64) -> Result<()> {
        if self.stamp != Some(local_stamp(&self.source).await?) {
            self.started = false;
            return Err(Error::SourceChanged);
        }
        match remote.size(path).await? {
            Some(actual) if actual != length => Err(Error::Incomplete { expected: length, actual }),
            _ => Ok(()),
        }
    }

    async fn send_direct(&mut self, remote: &mut dyn Remote, target: &str, length: u64, progress: &Progress) -> Result<()> {
        // Always from the start: what is there may just as well be the old file.
        self.unchanged(remote, target).await?;
        let before = self.torn;
        self.torn = true;
        match self.send(remote, target, 0, progress).await {
            // It was not even opened.
            Err(e) if e.is_refusal() && progress.done() == 0 => {
                self.torn = before;
                return Err(e);
            }
            result => result?,
        }
        self.verify(remote, target, length).await?;
        self.torn = false;
        self.date(remote, target).await?;
        Ok(())
    }

    /// The time goes along, or comparing two folders would find everything changed that was just transferred.
    async fn date(&self, remote: &mut dyn Remote, path: &str) -> Result<()> {
        let Some((_, Some(at))) = self.stamp else { return Ok(()) };
        match remote.set_modified(path, at).await {
            Err(e) if e.is_transient() => Err(e),
            _ => Ok(()),
        }
    }

    async fn unchanged(&self, remote: &mut dyn Remote, target: &str) -> Result<()> {
        // What we have done ourselves does not count.
        let Some(stamp) = self.only.filter(|_| self.aside.is_none() && !self.torn) else { return Ok(()) };
        match remote.stat(target).await {
            Ok(e) if (e.size, e.modified) == stamp => Ok(()),
            Ok(_) | Err(Error::NotFound) => Err(Error::ChangedOnServer),
            Err(e) => Err(e),
        }
    }

    /// Makes sure that nobody else can read the new file while the old one is private.
    async fn begin_private(&self, remote: &mut dyn Remote) -> Result<()> {
        remote.write(&self.growing, 0, &mut tokio::io::empty(), &Progress::default()).await?;
        match remote.set_mode(&self.growing, 0o600).await {
            Err(e) if e.is_transient() => Err(e),
            _ => Ok(()),
        }
    }

    /// Lets the complete file take its place.
    async fn place(&mut self, remote: &mut dyn Remote, target: &str) -> Result<()> {
        if !self.overwrite {
            return remote.rename(&self.growing, target).await;
        }
        let refused = match remote.replace(&self.growing, target).await {
            Ok(()) => return self.clear_aside(remote).await,
            Err(e) if e.is_transient() => return Err(e),
            Err(e) => e,
        };
        if self.aside.is_some() || !exists(remote, target).await? {
            return Err(refused);
        }
        // Not over an existing file, then. The old one makes room, and is only deleted once the new one is there.
        let aside = format!("{}-old", self.growing);
        self.aside = Some(aside.clone());
        if let Err(e) = remote.replace(target, &aside).await {
            if !e.is_transient() {
                self.aside = None;
            }
            return Err(e);
        }
        match remote.replace(&self.growing, target).await {
            Ok(()) => self.clear_aside(remote).await,
            Err(e) if e.is_transient() => Err(e),
            Err(e) => {
                if remote.replace(&aside, target).await.is_ok() {
                    self.aside = None;
                }
                Err(e)
            }
        }
    }

    async fn clear_aside(&mut self, remote: &mut dyn Remote) -> Result<()> {
        if let Some(aside) = &self.aside {
            match remote.remove_file(aside).await {
                Err(e) if e.is_transient() => return Err(e),
                // The new file is in place. A leftover is no reason to call the upload failed.
                _ => self.aside = None,
            }
        }
        Ok(())
    }

    /// The connection broke while the file was taking its place. Did it?
    async fn was_placed(&mut self, remote: &mut dyn Remote, target: &str, length: u64) -> Result<bool> {
        if let Some(aside) = self.aside.clone() {
            if !exists(remote, &aside).await? {
                self.aside = None;
            }
        }
        if exists(remote, &self.growing).await? {
            return Ok(false);
        }
        match remote.size(target).await {
            Ok(size) if size.is_none_or(|s| s == length) => {
                self.clear_aside(remote).await?;
                (self.started, self.left, self.placing) = (false, false, false);
                Ok(true)
            }
            Ok(_) | Err(Error::NotFound) => {
                (self.placing, self.started, self.left) = (false, false, false);
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
}

#[async_trait::async_trait]
impl Work for Upload {
    async fn attempt(&mut self, remote: &mut dyn Remote, progress: &Progress) -> Result<()> {
        let stamp = local_stamp(&self.source).await?;
        if self.stamp != Some(stamp) {
            // Not the file we began with, so what is on the server is of no use.
            (self.stamp, self.started, self.placing) = (Some(stamp), false, false);
        }
        let length = stamp.0.unwrap_or(0);
        let target = self.look(remote).await?;
        if self.placing && self.was_placed(remote, &target, length).await? {
            return Ok(());
        }
        if self.direct {
            return self.send_direct(remote, &target, length, progress).await;
        }
        loop {
            let offset = if self.started { arrived(remote, &self.growing).await?.filter(|n| *n <= length).unwrap_or(0).min(self.sure) } else { 0 };
            let resumed = offset > 0;
            if offset < length || length == 0 {
                (self.started, self.left) = (true, true);
                progress.set(offset);
                let growing = self.growing.clone();
                let sent = match self.mode {
                    Some(_) if offset == 0 => self.begin_private(remote).await,
                    _ => Ok(()),
                };
                self.sure = offset;
                let sent = match sent {
                    Ok(()) => self.send(remote, &growing, offset, progress).await,
                    Err(e) => Err(e),
                };
                self.sure = remote.sure().unwrap_or(u64::MAX);
                match sent {
                    Ok(()) => {}
                    Err(e) if resumed && e.is_refusal() => {
                        // Cannot continue files, then from the start.
                        self.started = false;
                        continue;
                    }
                    Err(e) if e.is_forbidden() && progress.done() == 0 => {
                        // Maybe only this file may be written, but no others next to it.
                        (self.started, self.left) = (false, false);
                        self.direct = true;
                        return self.send_direct(remote, &target, length, progress).await.map_err(|second| if second.is_refusal() { e } else { second });
                    }
                    Err(e) => {
                        // Pieces are on their way side by side. After one was refused, later ones may have arrived, and
                        // the length says nothing any more.
                        self.started = e.is_transient() || matches!(e, Error::Cancelled);
                        return Err(e);
                    }
                }
            }
            progress.set(length);
            let growing = self.growing.clone();
            match self.verify(remote, &growing, length).await {
                Err(Error::Incomplete { .. }) if resumed => {
                    self.started = false;
                    continue;
                }
                result => result?,
            }
            break;
        }
        if let Some(mode) = self.mode {
            match remote.set_mode(&self.growing, mode).await {
                Err(e) if e.is_transient() => return Err(e),
                // Not every server knows permissions.
                _ => {}
            }
        }
        let growing = self.growing.clone();
        self.date(remote, &growing).await?;
        self.unchanged(remote, &target).await?;
        self.placing = true;
        match self.place(remote, &target).await {
            Ok(()) => {
                (self.started, self.left, self.placing) = (false, false, false);
                Ok(())
            }
            Err(e) if e.is_forbidden() && self.aside.is_none() => {
                // May write but not rename.
                self.placing = false;
                self.send_direct(remote, &target, length, progress).await?;
                let _ = remote.remove_file(&self.growing).await;
                (self.started, self.left) = (false, false);
                Ok(())
            }
            Err(e) => {
                self.placing = e.is_transient();
                Err(e)
            }
        }
    }
}

async fn exists(remote: &mut dyn Remote, path: &str) -> Result<bool> {
    match remote.stat(path).await {
        Ok(_) => Ok(true),
        Err(Error::NotFound) => Ok(false),
        Err(e) => Err(e),
    }
}

/// How much of a growing file is there.
async fn arrived(remote: &mut dyn Remote, path: &str) -> Result<Option<u64>> {
    match remote.size(path).await {
        Err(e) if e.is_transient() => Err(e),
        size => Ok(size.unwrap_or(None)),
    }
}

pub(crate) async fn local_stamp(path: &Path) -> Result<Stamp> {
    let meta = fs::metadata(path).await.map_err(Error::local)?;
    if !meta.is_file() {
        return Err(Error::NotAFile);
    }
    Ok((Some(meta.len()), meta.modified().ok()))
}

pub struct Download {
    source: String,
    dest: PathBuf,
    overwrite: bool,
    stamp: Option<Stamp>,
    growing: PathBuf,
    /// What is under the growing name can be continued.
    started: bool,
    /// Something of ours may be under the growing name, whether it is of use or not.
    left: bool,
}

/// Takes no more than was announced. Otherwise a server could fill the whole disk.
struct Capped<'a> {
    file: &'a mut fs::File,
    room: Option<u64>,
    over: bool,
}

impl AsyncWrite for Capped<'_> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        let n = self.room.map_or(data.len(), |r| data.len().min(usize::try_from(r).unwrap_or(usize::MAX)));
        if n == 0 && !data.is_empty() {
            self.over = true;
            return Poll::Ready(Err(std::io::Error::other("more than was announced")));
        }
        let written = std::task::ready!(Pin::new(&mut *self.file).poll_write(cx, &data[..n]))?;
        self.room = self.room.map(|r| r - written as u64);
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.file).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.file).poll_shutdown(cx)
    }
}

impl Download {
    /// Without `overwrite`, an existing file leads to [`Error::Exists`].
    pub fn new(source: impl Into<String>, dest: impl Into<PathBuf>, overwrite: bool) -> Download {
        let dest: PathBuf = dest.into();
        let growing = dest.with_file_name(growing_name(&dest.file_name().unwrap_or_default().to_string_lossy()));
        Download { source: source.into(), dest, overwrite, stamp: None, growing, started: false, left: false }
    }

    pub async fn run(&mut self, line: &mut Line, progress: &Progress) -> Result<()> {
        // A link here should stay one, and its file be replaced.
        if let (true, Ok(real)) = (self.overwrite && !self.left, fs::canonicalize(&self.dest).await) {
            self.growing = real.with_file_name(self.growing.file_name().expect("made with one"));
            self.dest = real;
        }
        self.free().await?;
        line.persist(self, progress).await
    }

    /// Whether `discard` has something to do.
    pub fn has_leftovers(&self) -> bool {
        self.left
    }

    pub(crate) fn overwrite(&mut self) {
        self.overwrite = true;
    }

    /// Removes the unfinished file from this computer.
    pub async fn discard(&mut self) -> Result<()> {
        self.started = false;
        match fs::remove_file(&self.growing).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::local(e)),
            _ => {}
        }
        self.left = false;
        Ok(())
    }

    async fn stat(&self, remote: &mut dyn Remote) -> Result<Stamp> {
        let entry = remote.stat(&self.source).await?;
        if entry.kind != Kind::File {
            return Err(Error::NotAFile);
        }
        let size = match entry.size {
            None => remote.size(&self.source).await?,
            size => size,
        };
        Ok((size, entry.modified))
    }

    /// The file under the growing name. Never one that somebody else has put there, nor a link.
    async fn open(&mut self, offset: u64) -> std::io::Result<fs::File> {
        if offset == 0 {
            self.discard().await.map_err(std::io::Error::other)?;
            // As private as the one it replaces, from the first byte on.
            let private = self.overwrite && fs::metadata(&self.dest).await.is_ok();
            return fs::OpenOptions::new().write(true).create_new(true).mode(if private { 0o600 } else { 0o666 }).open(&self.growing).await;
        }
        fs::OpenOptions::new().write(true).custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).open(&self.growing).await
    }

    /// Is the destination free for us?
    async fn free(&self) -> Result<()> {
        match fs::symlink_metadata(&self.dest).await {
            Ok(meta) if !self.overwrite || meta.is_dir() => Err(Error::Exists),
            _ => Ok(()),
        }
    }

    async fn place(&self) -> Result<()> {
        if self.overwrite {
            if let Ok(old) = fs::metadata(&self.dest).await {
                let _ = fs::set_permissions(&self.growing, old.permissions()).await;
            }
            return fs::rename(&self.growing, &self.dest).await.map_err(Error::local);
        }
        let (from, to) = (self.growing.clone(), self.dest.clone());
        tokio::task::spawn_blocking(move || crate::local::rename_new(&from, &to)).await.expect("does not panic").map_err(Error::local)
    }
}

#[async_trait::async_trait]
impl Work for Download {
    async fn attempt(&mut self, remote: &mut dyn Remote, progress: &Progress) -> Result<()> {
        let stamp = self.stat(remote).await?;
        let expected = stamp.0;
        // Without an exact time, a change in between could go unnoticed and the parts would not fit together.
        if self.stamp != Some(stamp) || stamp.1.is_none() || !remote.tells_time() {
            (self.stamp, self.started) = (Some(stamp), false);
        }
        loop {
            let there = if self.started { fs::symlink_metadata(&self.growing).await.map(|m| m.len()).unwrap_or(0) } else { 0 };
            // Without knowing the size there is no telling whether the parts fit together.
            let offset = expected.filter(|size| there <= *size).map_or(0, |_| there);
            let resumed = offset > 0;
            let mut file = self.open(offset).await.map_err(Error::local)?;
            (self.started, self.left) = (true, true);
            file.seek(std::io::SeekFrom::Start(offset)).await.map_err(Error::local)?;
            if expected != Some(offset) || offset == 0 {
                let mut capped = Capped { file: &mut file, room: expected.map(|e| e - offset), over: false };
                let result = remote.read(&self.source, offset, &mut capped, progress).await;
                if capped.over {
                    self.started = false;
                    return Err(Error::SourceChanged);
                }
                match result {
                    Err(e) if resumed && e.is_refusal() => {
                        self.started = false;
                        continue;
                    }
                    result => {
                        // What has arrived counts for the next attempt, so it must be in the file before that looks.
                        let flushed = file.flush().await;
                        result?;
                        flushed.map_err(Error::local)?;
                    }
                }
            }
            file.sync_all().await.map_err(Error::local)?;
            let actual = file.metadata().await.map_err(Error::local)?.len();
            match expected {
                Some(expected) if expected != actual => {
                    self.started = false;
                    if resumed {
                        continue;
                    }
                    let now = remote.size(&self.source).await?;
                    return Err(if now == Some(expected) { Error::Incomplete { expected, actual } } else { Error::SourceChanged });
                }
                _ => break,
            }
        }
        // It may have been changed while it was read, and then this is neither the old one nor the new.
        if self.stat(remote).await? != stamp {
            self.started = false;
            return Err(Error::SourceChanged);
        }
        // Times from a listing for people may be hours off.
        if let Some(at) = stamp.1.filter(|_| remote.tells_time()) {
            let growing = self.growing.clone();
            let _ = tokio::task::spawn_blocking(move || crate::local::set_modified(&growing, at)).await;
        }
        self.place().await?;
        (self.started, self.left) = (false, false);
        Ok(())
    }
}
