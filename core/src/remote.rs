use std::time::SystemTime;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{Entry, Error, Kind, Progress, Protocol, Result};

/// A complete file that is to take its place.
#[derive(Debug, Clone)]
pub struct Move {
    pub from: String,
    pub to: String,
    /// Otherwise something that is already there leads to [`Error::Exists`].
    pub overwrite: bool,
}

/// An open connection to a server. All paths are absolute.
///
/// Once a method has returned [`Error::ConnectionLost`], the connection is dead and a new one is needed.
#[async_trait]
pub trait Remote: Send {
    /// What is really spoken, never [`Protocol::Auto`].
    fn protocol(&self) -> Protocol;

    /// The folder the server starts in.
    async fn home(&mut self) -> Result<String>;
    async fn list(&mut self, folder: &str) -> Result<Vec<Entry>>;
    async fn stat(&mut self, path: &str) -> Result<Entry>;
    /// `None` if the file is there but the server does not tell its size.
    async fn size(&mut self, path: &str) -> Result<Option<u64>>;
    /// Where a link finally leads, `None` if the server cannot say.
    async fn resolve(&mut self, path: &str) -> Result<Option<String>>;

    async fn create_folder(&mut self, path: &str) -> Result<()>;
    /// Fails with `Exists` instead of replacing something.
    async fn rename(&mut self, from: &str, to: &str) -> Result<()>;
    /// Puts `from` in the place of `to`. Not every server can do this if `to` exists.
    async fn replace(&mut self, from: &str, to: &str) -> Result<()>;
    /// Also deletes links, and only the link itself.
    async fn remove_file(&mut self, path: &str) -> Result<()>;
    /// Many files, with one result for each in the same order. Stops at the first that fails if they go one by one.
    async fn remove_files(&mut self, paths: &[String]) -> Vec<Result<()>> {
        let mut results = Vec::with_capacity(paths.len());
        for path in paths {
            results.push(self.remove_file(path).await);
            if matches!(results.last(), Some(Err(_))) {
                break;
            }
        }
        results
    }
    /// Only empty folders.
    async fn remove_folder(&mut self, path: &str) -> Result<()>;
    async fn set_mode(&mut self, path: &str, mode: u32) -> Result<()>;
    /// The last look before a folder is emptied: whether `path` really is one, and not a link to one or something else by
    /// now. If so nothing happens, otherwise it is deleted like a file. When in doubt this is an error, because what is
    /// behind a link must not be deleted with it.
    async fn remove_unless_folder(&mut self, path: &str) -> Result<bool> {
        let entry = self.stat(path).await?;
        if entry.kind == Kind::Folder && entry.link.is_none() {
            return Ok(true);
        }
        self.remove_file(path).await.map(|_| false)
    }
    /// Whether the time from `stat` is precise enough to notice every change.
    fn tells_time(&self) -> bool {
        true
    }
    /// The same about the times in listings.
    fn lists_time(&self) -> bool {
        true
    }
    /// Sets when a file was last changed. Whoever cannot do that answers with an error, which is no reason to give up.
    async fn set_modified(&mut self, _path: &str, _at: SystemTime) -> Result<()> {
        Err(Error::Unsupported)
    }
    /// Up to where the last `write` has certainly arrived without holes. `None` if that is as far as the file goes.
    fn sure(&self) -> Option<u64> {
        None
    }
    /// The connection is out of step because somebody stopped waiting for an answer. It must not be used any more.
    fn is_broken(&self) -> bool {
        false
    }

    /// Copies the file from `offset` on into `to`.
    async fn read(&mut self, path: &str, offset: u64, to: &mut (dyn AsyncWrite + Send + Unpin), progress: &Progress) -> Result<()>;
    /// With offset 0 the file is created or emptied, otherwise continued.
    async fn write(&mut self, path: &str, offset: u64, from: &mut (dyn AsyncRead + Send + Unpin), progress: &Progress) -> Result<()>;

    /// Lets the server unpack a `tar` archive into a folder while it arrives. Only possible with more than file access.
    async fn unpack(&mut self, _folder: &str, _archive: Box<dyn AsyncRead + Send + Unpin>) -> Result<()> {
        Err(Error::Unsupported)
    }
    /// Moves many files without waiting for each. A file that is replaced passes on its permissions, and anything but a
    /// plain file is never replaced. One result for each, in the same order.
    async fn move_all(&mut self, moves: &[Move]) -> Vec<Result<()>> {
        moves.iter().map(|_| Err(Error::Unsupported)).collect()
    }

    /// Keeps the server from hanging up while nothing happens.
    async fn keep_alive(&mut self) -> Result<()>;
    async fn close(&mut self);
}
