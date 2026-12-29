use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::path::{is_safe_name, name};
use crate::{Browser, Download, Error, Line, Progress, Result, Upload};

/// A file of a server that is open in a program on this computer.
///
/// The program works with a copy. Every time the copy was saved, it goes to the server, unless the file there has
/// changed in the meantime.
pub struct Edit {
    browser: Arc<Browser>,
    path: String,
    /// Only the user can open it. Programs may put more into it than the copy.
    folder: Folder,
    copy: PathBuf,
    state: Mutex<State>,
}

type Stamp = (Option<u64>, Option<SystemTime>);

/// Lies next to the folder, so that the next start knows what a crash has left behind.
#[derive(Serialize, Deserialize)]
struct Note {
    name: String,
    /// The copy as it was when it was last the same as on the server.
    copy: Stamp,
}

/// Disappears with everything in it, unless the copy was handed over.
struct Folder {
    path: PathBuf,
    keep: bool,
}

impl Folder {
    fn note(&self) -> PathBuf {
        self.path.with_extension("json")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

struct State {
    /// The copy as it was when it was last the same as on the server.
    copy: Stamp,
    /// The file on the server at that time.
    server: Stamp,
    /// The state that could not be uploaded and is not tried again by itself.
    refused: Option<Stamp>,
    /// An upload that did not get through and can go on.
    upload: Option<(Stamp, Upload)>,
}

impl Edit {
    /// Fetches the file at `path` into a new folder inside of `base`.
    pub async fn open(browser: Arc<Browser>, base: &Path, path: &str, progress: &Progress) -> Result<Edit> {
        let name = name(path);
        if !is_safe_name(name) {
            return Err(Error::BadName);
        }
        let mut random = [0; 8];
        aws_lc_rs::rand::fill(&mut random).expect("the system has random numbers");
        let mut folder = Folder { path: base.join(format!("{:016x}", u64::from_be_bytes(random))), keep: false };
        let private = folder.path.clone();
        tokio::task::spawn_blocking(move || {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(private)
        })
        .await
        .expect("does not panic")
        .map_err(Error::local)?;
        let copy = folder.path.join(name);
        let (server, now) = {
            let before = browser.stat(path).await?;
            // Its own connection: a big file should not keep anybody from looking around.
            let mut line = Line::new(browser.connector().clone());
            let mut download = Download::new(path, &copy, false);
            let result = download.run(&mut line, progress).await;
            line.close().await;
            result?;
            ((before.size, before.modified), stamp(&copy).await?)
        };
        remember(&folder, name, now).map_err(Error::local)?;
        folder.keep = true;
        Ok(Edit { browser, path: path.into(), folder, state: Mutex::new(State { copy: now, server, refused: None, upload: None }), copy })
    }

    /// Cleans up what a crash or the end of the session has left in `base`. Copies that are the same as on the server
    /// are deleted. Anything else is moved to `safe`. Returns the names and the folder where they are now.
    pub fn tidy(base: &Path, safe: &Path) -> Option<(Vec<String>, PathBuf)> {
        let (mut names, mut at) = (Vec::new(), safe.to_path_buf());
        for item in std::fs::read_dir(base).ok()?.flatten().filter(|i| i.file_type().is_ok_and(|t| t.is_dir())) {
            let folder = Folder { path: item.path(), keep: true };
            // Without a note nobody has ever worked with it: the download did not get to its end.
            let Ok(bytes) = std::fs::read(folder.note()) else {
                let _ = std::fs::remove_dir_all(&folder.path);
                continue;
            };
            if let Ok(note) = serde_json::from_slice::<Note>(&bytes) {
                let copy = folder.path.join(&note.name);
                if is_safe_name(&note.name) && look(&copy).is_ok_and(|now| now == note.copy) {
                    let _ = std::fs::remove_file(copy);
                }
            }
            if let Some((more, there)) = rescue(&folder, safe) {
                names.extend(more);
                at = there;
            }
        }
        (!names.is_empty()).then_some((names, at))
    }

    /// The copy to hand to a program.
    pub fn copy(&self) -> &Path {
        &self.copy
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether something was saved that is not on the server.
    pub async fn is_ahead(&self) -> bool {
        let state = self.state.lock().await;
        // Without the copy there is nothing to lose.
        stamp(&self.copy).await.is_ok_and(|now| now != state.copy)
    }

    /// Returns when the copy was saved and has come to rest.
    pub async fn saved(&self) {
        let mut last = None;
        loop {
            tokio::time::sleep(PAUSE).await;
            // Many programs save by putting a new file in place, so for a moment there may be none.
            let now = stamp(&self.copy).await.ok();
            let state = self.state.lock().await;
            if now.is_some() && now == last && now != Some(state.copy) && now != state.refused {
                return;
            }
            last = now;
        }
    }

    /// Brings the copy to the server. If the file there is not the one that was fetched, this fails with
    /// [`Error::ChangedOnServer`] unless `anyway` is set. After an error the copy stays, and only a newer
    /// one makes [`Edit::saved`] return again.
    pub async fn upload(&self, anyway: bool) -> Result<()> {
        let mut state = self.state.lock().await;
        let now = stamp(&self.copy).await?;
        let result = self.bring(&mut state, now, anyway).await;
        state.refused = result.is_err().then_some(now);
        result
    }

    async fn bring(&self, state: &mut State, now: Stamp, anyway: bool) -> Result<()> {
        if !anyway {
            match self.browser.stat(&self.path).await {
                Ok(e) if (e.size, e.modified) == state.server => {}
                Ok(_) | Err(Error::NotFound) => return Err(Error::ChangedOnServer),
                Err(e) => return Err(e),
            }
        }
        let (_, mut upload) = match state.upload.take() {
            Some(old) if old.0 == now => old,
            other => {
                if let Some((_, mut old)) = other {
                    let _ = self.browser.discard(&mut old).await;
                }
                (now, Upload::new(&self.copy, &self.path, true))
            }
        };
        // Looks once more right before the file takes its place: sending it may have taken a while.
        upload.only_replacing((!anyway).then_some(state.server));
        if let Err(e) = self.browser.upload(&mut upload, &Progress::default()).await {
            state.upload = upload.has_leftovers().then_some((now, upload));
            return Err(e);
        }
        state.copy = now;
        let _ = remember(&self.folder, name(&self.path), now);
        // If this fails, the next save asks instead of overwriting something.
        state.server = self.browser.stat(&self.path).await.map(|e| (e.size, e.modified)).unwrap_or_default();
        Ok(())
    }

    /// Ends the work with the copy and deletes it. What is not on the server is moved to `safe` instead, unless the
    /// user wants to `discard` it. So is everything else that was saved next to the copy. Returns like [`Edit::tidy`].
    pub async fn finish(&self, safe: &Path, discard: bool) -> Option<(Vec<String>, PathBuf)> {
        let mut state = self.state.lock().await;
        if let Some((_, mut upload)) = state.upload.take() {
            let _ = self.browser.discard(&mut upload).await;
        }
        if discard || look(&self.copy).is_ok_and(|now| now == state.copy) {
            let _ = std::fs::remove_file(&self.copy);
        }
        rescue(&self.folder, safe)
    }
}

fn remember(folder: &Folder, name: &str, copy: Stamp) -> std::io::Result<()> {
    let note = serde_json::to_vec(&Note { name: name.into(), copy }).expect("can always be written");
    crate::local::write_private(&folder.note(), &note)
}

/// Moves what is left to a place where the user finds it, then removes the folder.
fn rescue(folder: &Folder, safe: &Path) -> Option<(Vec<String>, PathBuf)> {
    use std::os::unix::fs::DirBuilderExt;
    let (mut names, mut stuck) = (Vec::new(), false);
    for item in std::fs::read_dir(&folder.path).ok()?.flatten() {
        let name = item.file_name();
        let shown = name.to_string_lossy().into_owned();
        // Notes that programs make for themselves while a file is open.
        if shown.starts_with(".~lock.") || shown.starts_with(".goutputstream-") || shown.starts_with('.') && shown.ends_with(".swp") {
            continue;
        }
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(safe);
        let there = |n: &str| safe.join(n).symlink_metadata().is_ok();
        let new = if there(&shown) { crate::queue::free_name(&shown, there) } else { shown.clone() };
        if move_file(&item.path(), &safe.join(&new)).is_ok() {
            names.push(new);
        } else {
            names.push(shown);
            stuck = true;
        }
    }
    if stuck {
        // It stays where it is, and the next start tries again.
        return Some((names, folder.path.clone()));
    }
    let _ = std::fs::remove_dir_all(&folder.path);
    let _ = std::fs::remove_file(folder.note());
    (!names.is_empty()).then(|| (names, safe.to_path_buf()))
}

/// Also to another disk, but then only single files.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if crate::local::rename_new(from, to).is_ok() {
        return Ok(());
    }
    if !from.symlink_metadata()?.is_file() {
        return Err(std::io::ErrorKind::Unsupported.into());
    }
    let mut new = std::fs::File::create_new(to)?;
    let copied = std::fs::File::open(from).and_then(|mut old| std::io::copy(&mut old, &mut new)).and_then(|_| new.sync_all());
    if let Err(e) = copied {
        let _ = std::fs::remove_file(to);
        return Err(e);
    }
    std::fs::remove_file(from)
}

const PAUSE: Duration = Duration::from_millis(500);

async fn stamp(path: &Path) -> Result<Stamp> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || look(&path)).await.expect("does not panic").map_err(Error::local)
}

fn look(path: &Path) -> std::io::Result<Stamp> {
    let meta = std::fs::metadata(path)?;
    Ok((Some(meta.len()), meta.modified().ok()))
}
