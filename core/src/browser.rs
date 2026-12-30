use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, MutexGuard};

use crate::tree::remove_all;
use crate::{pack, path, Connector, Entry, Error, Kind, Line, Progress, Protocol, Result, Upload};

/// The connection somebody is looking through. It comes back by itself, and can be used from several places,
/// one after the other. Transfers have their own, so that looking around never has to wait for them.
pub struct Browser {
    connector: Arc<Connector>,
    line: Mutex<Open>,
}

struct Open {
    line: Line,
    used: Instant,
}

impl Open {
    /// A dead connection must not be there for the next one.
    fn settle<T>(&mut self, result: Result<T>) -> Result<T> {
        if result.as_ref().is_err_and(|e| e.is_transient()) {
            self.line.hang_up();
        }
        result
    }
}

/// Asks once: whether something was done before the connection broke cannot be known here.
macro_rules! once {
    ($self:ident, $method:ident($($arg:expr),*)) => {{
        let mut open = $self.ready().await?;
        let result = open.line.remote().await?.$method($($arg),*).await;
        open.settle(result)
    }};
}

/// After this, a connection may have been closed by the server without us noticing.
const STALE: Duration = Duration::from_secs(20);

/// Up to so many files are deleted faster than a connection is made.
const QUICK: usize = 8;

impl Browser {
    pub fn new(connector: Arc<Connector>) -> Browser {
        let line = Line::new(connector.clone()).with_pauses([1, 3].map(Duration::from_secs).into());
        Browser { connector, line: Mutex::new(Open { line, used: Instant::now() }) }
    }

    pub fn connector(&self) -> &Arc<Connector> {
        &self.connector
    }

    /// Connects. This is where questions about trust come up. Returns what is spoken and the folder the server starts in.
    pub async fn connect(&self) -> Result<(Protocol, String)> {
        let mut open = self.ready().await?;
        let remote = open.line.remote().await?;
        Ok((remote.protocol(), remote.home().await?))
    }

    pub async fn list(&self, folder: &str) -> Result<Vec<Entry>> {
        let mut open = self.ready().await?;
        match open.line.remote().await?.list(folder).await {
            Err(e) if e.is_transient() => {
                open.line.hang_up();
                let result = open.line.remote().await?.list(folder).await;
                open.settle(result)
            }
            result => result,
        }
    }

    pub async fn stat(&self, path: &str) -> Result<Entry> {
        once!(self, stat(path))
    }

    pub async fn create_folder(&self, path: &str) -> Result<()> {
        once!(self, create_folder(path))
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        once!(self, rename(from, to))
    }

    /// Moves things from one folder to another one. Returns those that stay because the name is taken there.
    pub async fn move_into(&self, from: &str, names: &[String], to: &str) -> Result<Vec<String>> {
        let mut taken = Vec::new();
        for name in names {
            if !path::is_safe_name(name) {
                return Err(Error::BadName);
            }
            match self.rename(&path::join(from, name), &path::join(to, name)).await {
                Err(Error::Exists) => taken.push(name.clone()),
                result => result?,
            }
        }
        Ok(taken)
    }

    /// Whether times in listings are precise and in a known time zone. Only known once connected.
    pub(crate) async fn lists_time(&self) -> Result<bool> {
        Ok(self.ready().await?.line.remote().await?.lists_time())
    }

    pub async fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        once!(self, set_mode(path, mode))
    }

    /// Deletes entries of a listing of `folder` with everything in them, if there are many over several connections. `progress` counts
    /// across all of them. What may take a while gets a connection of its own if the server allows that, so that looking around goes on.
    pub async fn remove(&self, folder: &str, entries: &[Entry], progress: &Progress) -> Result<()> {
        let work = async {
            let mut again = false;
            if entries.len() > QUICK || entries.iter().any(|e| e.kind == Kind::Folder && e.link.is_none()) {
                if let Ok(mut own) = self.connector.connect().await {
                    let result = remove_all(own.as_mut(), Some(&self.connector), folder, entries, progress, false).await;
                    if !matches!(&result, Err(e) if e.is_transient()) {
                        own.close().await;
                        return result;
                    }
                    // It broke. The one for looking around takes over.
                    again = true;
                }
            }
            let mut open = self.ready().await?;
            let result = remove_all(open.line.remote().await?, Some(&self.connector), folder, entries, progress, again).await;
            open.settle(result)
        };
        // Also while it is waiting for its turn, or for a server that does not answer.
        tokio::select! {
            biased;
            _ = progress.cancelled() => Err(Error::Cancelled),
            result = work => result,
        }
    }

    pub(crate) async fn upload(&self, upload: &mut Upload, progress: &Progress) -> Result<()> {
        upload.run(&mut self.ready().await?.line, progress).await
    }

    pub(crate) async fn discard(&self, upload: &mut Upload) -> Result<()> {
        upload.discard(&mut self.ready().await?.line).await
    }

    /// Whether archives can be unpacked in this folder, and with which permissions.
    pub(crate) async fn unpacks(&self, folder: &str) -> Result<Option<u32>> {
        let mut open = self.ready().await?;
        let result = pack::probe(open.line.remote().await?, folder).await;
        open.settle(result)
    }

    /// Call it every half a minute or so. Does nothing if the connection is in use anyway.
    pub async fn keep_alive(&self) {
        if let Ok(mut open) = self.line.try_lock() {
            if open.line.is_open() {
                let alive = match open.line.remote().await {
                    Ok(remote) => remote.keep_alive().await.is_ok(),
                    Err(_) => false,
                };
                if !alive {
                    open.line.hang_up();
                }
                open.used = Instant::now();
            }
        }
    }

    pub async fn close(&self) {
        self.line.lock().await.line.close().await;
    }

    /// Our turn, with a connection that very likely works.
    async fn ready(&self) -> Result<MutexGuard<'_, Open>> {
        let mut open = self.line.lock().await;
        if open.line.is_open() && open.used.elapsed() > STALE && open.line.remote().await?.keep_alive().await.is_err() {
            open.line.hang_up();
        }
        open.used = Instant::now();
        Ok(open)
    }
}
