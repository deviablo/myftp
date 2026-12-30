//! A server that is only a folder on this computer. For demonstrations and screenshots.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use tokio::fs;
use tokio::io::{AsyncRead, AsyncSeekExt, AsyncWrite, ReadBuf};

use crate::local;
use crate::progress::{pump, Fault};
use crate::{Entry, Error, Progress, Protocol, Remote, Result};

#[derive(Clone)]
pub(crate) struct Pretend {
    root: PathBuf,
    protocol: Protocol,
}

impl Pretend {
    pub fn new(root: PathBuf, protocol: Protocol) -> Pretend {
        Pretend { root, protocol: if protocol == Protocol::Auto { Protocol::Sftp } else { protocol } }
    }

    fn real(&self, path: &str) -> Result<PathBuf> {
        crate::path::check(path)?;
        if path.split('/').any(|p| p == "..") {
            return Err(Error::BadName);
        }
        Ok(self.root.join(path.trim_start_matches('/')))
    }
}

/// So that there is something to see of the progress.
struct Slow<'a> {
    inner: &'a mut (dyn AsyncRead + Send + Unpin),
    pause: Pin<Box<tokio::time::Sleep>>,
}

impl<'a> Slow<'a> {
    fn new(inner: &'a mut (dyn AsyncRead + Send + Unpin)) -> Slow<'a> {
        Slow { inner, pause: Box::pin(tokio::time::sleep(Duration::from_millis(150))) }
    }
}

impl AsyncRead for Slow<'_> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        std::task::ready!(self.pause.as_mut().poll(cx));
        self.pause = Box::pin(tokio::time::sleep(Duration::from_millis(30)));
        Pin::new(&mut *self.inner).poll_read(cx, buf)
    }
}

fn fault(e: Fault) -> Error {
    match e {
        Fault::Cancelled => Error::Cancelled,
        Fault::Read(e) | Fault::Write(e) => local::plain(e),
    }
}

#[async_trait]
impl Remote for Pretend {
    fn protocol(&self) -> Protocol {
        self.protocol
    }

    async fn home(&mut self) -> Result<String> {
        Ok("/".into())
    }

    async fn list(&mut self, folder: &str) -> Result<Vec<Entry>> {
        local::list(&self.real(folder)?)
    }

    async fn stat(&mut self, path: &str) -> Result<Entry> {
        local::describe(&self.real(path)?)
    }

    async fn size(&mut self, path: &str) -> Result<Option<u64>> {
        Ok(self.stat(path).await?.size)
    }

    async fn resolve(&mut self, path: &str) -> Result<Option<String>> {
        let real = fs::canonicalize(self.real(path)?).await.map_err(local::plain)?;
        let root = fs::canonicalize(&self.root).await.map_err(local::plain)?;
        Ok(real.strip_prefix(root).ok().and_then(|p| p.to_str()).map(|p| format!("/{p}")))
    }

    async fn create_folder(&mut self, path: &str) -> Result<()> {
        local::create_folder(&self.real(path)?)
    }

    async fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        local::rename(&self.real(from)?, &self.real(to)?)
    }

    async fn replace(&mut self, from: &str, to: &str) -> Result<()> {
        fs::rename(self.real(from)?, self.real(to)?).await.map_err(local::plain)
    }

    async fn remove_file(&mut self, path: &str) -> Result<()> {
        fs::remove_file(self.real(path)?).await.map_err(local::plain)
    }

    async fn remove_folder(&mut self, path: &str) -> Result<()> {
        fs::remove_dir(self.real(path)?).await.map_err(local::plain)
    }

    async fn set_mode(&mut self, path: &str, mode: u32) -> Result<()> {
        fs::set_permissions(self.real(path)?, std::fs::Permissions::from_mode(mode)).await.map_err(local::plain)
    }

    async fn set_modified(&mut self, path: &str, at: SystemTime) -> Result<()> {
        local::set_modified(&self.real(path)?, at).map_err(local::plain)
    }

    async fn read(&mut self, path: &str, offset: u64, to: &mut (dyn AsyncWrite + Send + Unpin), progress: &Progress) -> Result<()> {
        let mut file = fs::File::open(self.real(path)?).await.map_err(local::plain)?;
        file.seek(std::io::SeekFrom::Start(offset)).await.map_err(local::plain)?;
        pump(&mut Slow::new(&mut file), to, offset, progress).await.map(drop).map_err(fault)
    }

    async fn write(&mut self, path: &str, offset: u64, from: &mut (dyn AsyncRead + Send + Unpin), progress: &Progress) -> Result<()> {
        let mut file = fs::OpenOptions::new().write(true).create(true).truncate(offset == 0).open(self.real(path)?).await.map_err(local::plain)?;
        file.seek(std::io::SeekFrom::Start(offset)).await.map_err(local::plain)?;
        pump(&mut Slow::new(from), &mut file, offset, progress).await.map(drop).map_err(fault)
    }

    async fn keep_alive(&mut self) -> Result<()> {
        Ok(())
    }

    async fn close(&mut self) {}
}
