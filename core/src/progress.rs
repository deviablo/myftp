use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// Shared between a running transfer and whoever watches it.
#[derive(Debug, Clone, Default)]
pub struct Progress {
    done: std::sync::Arc<AtomicU64>,
    cancel: CancellationToken,
}

impl Progress {
    /// Bytes of the file that are across, including those from before an interruption.
    pub fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Counts for itself, but stops together with this one.
    pub(crate) fn sharing_cancel(&self) -> Progress {
        Progress { done: Default::default(), cancel: self.cancel.clone() }
    }

    pub(crate) async fn cancelled(&self) {
        self.cancel.cancelled().await
    }

    pub(crate) fn set(&self, done: u64) {
        self.done.store(done, Ordering::Relaxed);
    }
}

/// Bytes per second over the last few seconds, so that the number stays readable.
#[derive(Debug, Default)]
pub struct Speed {
    seen: VecDeque<(Instant, u64)>,
}

impl Speed {
    const SPAN: Duration = Duration::from_secs(5);

    /// Takes note of how much is done in total and returns the speed.
    pub fn note(&mut self, now: Instant, done: u64) -> u64 {
        // A retry starts to count from a lower number.
        if self.seen.back().is_some_and(|(_, d)| *d > done) {
            self.seen.clear();
        }
        self.seen.push_back((now, done));
        // One older value stays, or a slow connection would show nothing most of the time.
        while self.seen.len() > 2 && now - self.seen[1].0 >= Speed::SPAN {
            self.seen.pop_front();
        }
        let (start, from) = self.seen[0];
        let time = (now - start).as_secs_f64();
        if time < 0.3 { 0 } else { ((done - from) as f64 / time) as u64 }
    }
}

#[derive(Debug)]
pub(crate) enum Fault {
    Read(io::Error),
    Write(io::Error),
    Cancelled,
}

/// Nothing moved for this long: the line is dead, even if nobody has told us.
pub(crate) const STALLED: Duration = Duration::from_secs(60);

/// Copies until the end and counts. Unlike `tokio::io::copy` it can be stopped, notices a dead line and knows
/// which side failed.
pub(crate) async fn pump(from: &mut (dyn AsyncRead + Send + Unpin), to: &mut (dyn AsyncWrite + Send + Unpin), offset: u64, progress: &Progress) -> Result<u64, Fault> {
    let stalled = || io::Error::from(io::ErrorKind::TimedOut);
    let mut buffer = vec![0; 128 * 1024];
    let mut done = offset;
    progress.set(done);
    loop {
        let read = tokio::select! {
            biased;
            _ = progress.cancelled() => return Err(Fault::Cancelled),
            r = tokio::time::timeout(STALLED, from.read(&mut buffer)) => r.unwrap_or_else(|_| Err(stalled())),
        };
        let n = match read {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return Err(Fault::Read(e)),
        };
        let mut rest = &buffer[..n];
        while !rest.is_empty() {
            let written = tokio::select! {
                biased;
                _ = progress.cancelled() => return Err(Fault::Cancelled),
                r = tokio::time::timeout(STALLED, to.write(rest)) => r.unwrap_or_else(|_| Err(stalled())),
            };
            match written {
                Ok(0) => return Err(Fault::Write(io::ErrorKind::WriteZero.into())),
                Ok(n) => {
                    rest = &rest[n..];
                    done += n as u64;
                    progress.set(done);
                }
                Err(e) => return Err(Fault::Write(e)),
            }
        }
    }
    match tokio::time::timeout(STALLED, to.flush()).await {
        Ok(Ok(())) => Ok(done),
        Ok(Err(e)) => Err(Fault::Write(e)),
        Err(_) => Err(Fault::Write(stalled())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_follows_the_last_seconds() {
        let (mut speed, start) = (Speed::default(), Instant::now());
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(speed.note(at(0), 0), 0);
        assert_eq!(speed.note(at(100), 500), 0, "too early to tell");
        assert_eq!(speed.note(at(1000), 1000), 1000);
        for i in 2..=20 {
            speed.note(at(i * 1000), i * 3000);
        }
        assert_eq!(speed.note(at(21000), 63000), 3000);
        assert_eq!(speed.note(at(22000), 10), 0, "starts over");
    }
}
