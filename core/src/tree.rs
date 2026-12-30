//! Deletes folders with everything in them, several things at a time.

use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use crate::path::{self, join};
use crate::queue::DEEP;
use crate::sftp::MANY;
use crate::{Connector, Entry, Error, Kind, Line, Progress, Protocol, Remote, Result};

/// Deletes something from a listing of `folder`, with everything in it. Links are deleted, never what they point to.
///
/// `progress` counts what is gone so far.
pub async fn remove_tree(remote: &mut dyn Remote, folder: &str, entry: &Entry, progress: &Progress) -> Result<()> {
    remove_all(remote, None, folder, std::slice::from_ref(entry), progress, false).await
}

/// Files that are handed out together. Calling it off takes effect after so many at the latest.
const CHUNK: usize = 64;
/// With the one that is there already.
const HANDS: usize = 4;
/// So many answers to wait for are worth signing in once more.
const WORTH: usize = 40;

enum Task {
    /// Look what is in a folder.
    Enter(usize),
    /// These files of a folder.
    Files(Option<usize>, Vec<String>),
    /// The folder itself, now that it is empty.
    Leave(usize),
}

struct Folder {
    path: String,
    above: Option<usize>,
    /// Tasks and folders in it that are not done yet.
    left: usize,
}

struct State {
    folders: Vec<Folder>,
    /// Worked off from the end, so that what was looked at last is emptied next.
    pile: Vec<(Task, bool)>,
    /// Went wrong while others were at work. Some servers cannot even list a folder while something in it is deleted,
    /// so it is tried once more with nobody else around, before anything goes on.
    hard: Vec<Task>,
    alone: bool,
    helpers: usize,
    busy: usize,
    gone: u64,
    failed: Option<Error>,
}

struct Job<'a> {
    state: Mutex<State>,
    changed: Notify,
    progress: &'a Progress,
    /// Sends many deletions without waiting for each answer.
    quick: bool,
    /// How deep the folder is where it begins.
    depth: usize,
    /// Somebody else has begun. The server may still be busy with what the lost connection had asked for, so anything can
    /// vanish at any time, also what was only just listed.
    begun: bool,
}

/// Deletes entries of a listing of `folder`. With a `connector`, further connections help if there is much to do.
/// `again` goes on with what was begun before, so some of it may be gone already.
pub(crate) async fn remove_all(remote: &mut dyn Remote, connector: Option<&Arc<Connector>>, folder: &str, entries: &[Entry], progress: &Progress, again: bool) -> Result<()> {
    if entries.iter().any(|e| !path::is_safe_name(&e.name)) {
        return Err(Error::BadName);
    }
    let mut state = State { folders: Vec::new(), pile: Vec::new(), hard: Vec::new(), alone: false, helpers: 0, busy: 0, gone: if again { progress.done() } else { 0 }, failed: None };
    state.found(None, folder, entries);
    let job = Job { state: Mutex::new(state), changed: Notify::new(), progress, quick: remote.protocol() == Protocol::Sftp, depth: folder.matches('/').count(), begun: again };
    let helpers = async {
        if let Some(connector) = connector {
            let help = || job.help(connector);
            tokio::join!(help(), help(), help());
        }
    };
    const { assert!(HANDS == 4) };
    let (own, ()) = tokio::join!(job.work(remote, true), helpers);
    own?;
    let state = job.state.into_inner().unwrap();
    state.failed.map_or(Ok(()), Err)
}

impl State {
    fn found(&mut self, inside: Option<usize>, path: &str, entries: &[Entry]) {
        let (folders, files): (Vec<_>, Vec<_>) = entries.iter().partition(|e| e.kind == Kind::Folder && e.link.is_none());
        let mut count = 0;
        for f in folders {
            self.folders.push(Folder { path: join(path, &f.name), above: inside, left: 0 });
            self.pile.push((Task::Enter(self.folders.len() - 1), false));
            count += 1;
        }
        // Last, so that they are the first to go: the folder was looked at just now.
        for some in files.chunks(CHUNK) {
            self.pile.push((Task::Files(inside, some.iter().map(|e| join(path, &e.name)).collect()), false));
            count += 1;
        }
        if let Some(i) = inside {
            self.folders[i].left += count;
            if self.folders[i].left == 0 {
                self.pile.push((Task::Leave(i), false));
            }
        }
    }

    /// Something in this folder is done. Once it was the last, the folder can go.
    fn done(&mut self, inside: Option<usize>) {
        if let Some(i) = inside {
            self.folders[i].left -= 1;
            if self.folders[i].left == 0 {
                self.pile.push((Task::Leave(i), false));
            }
        }
    }

    fn is_over(&self) -> bool {
        self.failed.is_some() || self.pile.is_empty() && self.hard.is_empty() && self.busy == 0
    }
}

impl Job<'_> {
    /// Waits until `f` finds something.
    async fn when<T>(&self, mut f: impl FnMut(&mut State) -> Option<T>) -> T {
        loop {
            let mut changed = std::pin::pin!(self.changed.notified());
            changed.as_mut().enable();
            if let Some(found) = f(&mut self.state.lock().unwrap()) {
                return found;
            }
            changed.await;
        }
    }

    fn change<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let result = f(&mut self.state.lock().unwrap());
        self.changed.notify_waiters();
        result
    }

    /// How many answers there are to wait for, as far as we know.
    fn rounds(&self, state: &State) -> usize {
        state.pile.iter().map(|(t, _)| match t {
            Task::Files(_, f) if self.quick => f.len().div_ceil(32),
            Task::Files(_, f) => f.len(),
            Task::Enter(_) => 5,
            Task::Leave(_) => 1,
        }).sum()
    }

    /// Joins in if it is worth it. If the server does not want another connection, it goes on without.
    async fn help(&self, connector: &Arc<Connector>) {
        if !self.when(|s| if s.is_over() { Some(false) } else { (self.rounds(s) >= WORTH).then_some(true) }).await {
            return;
        }
        let mut line = Line::new(connector.clone());
        let connected = tokio::select! {
            r = line.remote() => r.is_ok(),
            _ = self.when(|s| s.is_over().then_some(())) => false,
        };
        if connected {
            if let Ok(remote) = line.remote().await {
                self.change(|s| s.helpers += 1);
                let _ = self.work(remote, false).await;
            }
            line.close().await;
        }
    }

    /// Only the `first` one may fail because of its connection. The others just leave their work to it.
    async fn work(&self, remote: &mut dyn Remote, first: bool) -> Result<()> {
        loop {
            if self.progress.is_cancelled() {
                self.change(|s| s.failed = Some(Error::Cancelled));
            }
            let next = self.when(|s| {
                if s.is_over() {
                    return Some(None);
                }
                let next = if s.alone {
                    return None;
                } else if !s.hard.is_empty() {
                    if !first || s.busy > 0 {
                        return None;
                    }
                    s.alone = true;
                    (s.hard.pop()?, true)
                } else {
                    s.pile.pop()?
                };
                s.busy += 1;
                Some(Some((next, s.alone)))
            }).await;
            let Some(((task, again), alone)) = next else { return Ok(()) };
            let again = again || self.begun;
            let result = self.perform(remote, &task, again, alone).await;
            let lost = matches!(&result, Err(e) if e.is_transient());
            self.change(|s| {
                s.busy -= 1;
                s.alone = false;
                match result {
                    Ok(()) => {}
                    // Gone already, or not readable while others are at work. Alone it will show.
                    Err(Error::NotFound) if again && !alone => s.hard.push(task),
                    Err(_) if lost && !first => s.pile.push((task, true)),
                    Err(e) if lost || alone || s.helpers == 0 => {
                        s.failed.get_or_insert(e);
                    }
                    Err(_) => s.hard.push(task),
                }
            });
            if lost {
                return Ok(());
            }
        }
    }

    /// `again` means that somebody has begun with it before, so some of it may be gone already. That a folder is gone is
    /// only believed when this one is `alone`: otherwise it may just not have been readable.
    async fn perform(&self, remote: &mut dyn Remote, task: &Task, again: bool, alone: bool) -> Result<()> {
        // How many it was, which nobody has counted yet.
        let fine = |r: Result<()>| match r {
            Err(Error::NotFound) if again => Ok(0),
            r => r.map(|()| 1),
        };
        let path = |i: usize| self.state.lock().unwrap().folders[i].path.clone();
        match task {
            Task::Files(inside, files) => {
                let results = remote.remove_files(files).await;
                let mut gone = 0;
                let mut all = Ok(());
                for r in results.into_iter().map(fine) {
                    match r {
                        Ok(n) => gone += n,
                        // A lost connection matters more than what else went wrong.
                        Err(e) if all.is_ok() || e.is_transient() => all = Err(e),
                        Err(_) => {}
                    }
                }
                self.count(gone);
                all?;
                self.change(|s| s.done(*inside));
            }
            Task::Enter(i) => {
                let path = path(*i);
                let above = |s: &mut State| s.folders[*i].above;
                match remote.remove_unless_folder(&path).await {
                    Ok(true) => {}
                    Ok(false) => {
                        self.count(1);
                        self.change(|s| {
                            let above = above(s);
                            s.done(above);
                        });
                        return Ok(());
                    }
                    Err(e) => {
                        if !alone {
                            return Err(e);
                        }
                        fine(Err(e))?;
                        self.change(|s| {
                            let above = above(s);
                            s.done(above);
                        });
                        return Ok(());
                    }
                }
                let entries = match remote.list(&path).await {
                    // It went just now.
                    Err(Error::NotFound) if again && alone => {
                        self.change(|s| {
                            let above = above(s);
                            s.done(above);
                        });
                        return Ok(());
                    }
                    result => result?,
                };
                // A server could always show one more folder inside.
                if path.matches('/').count() > self.depth + DEEP || self.state.lock().unwrap().folders.len() > MANY {
                    self.change(|s| s.failed = Some(Error::Server("the folders lead in circles".into())));
                    return Ok(());
                }
                self.change(|s| s.found(Some(*i), &path, &entries));
            }
            Task::Leave(i) => {
                self.count(fine(remote.remove_folder(&path(*i)).await)?);
                self.change(|s| {
                    let above = s.folders[*i].above;
                    s.done(above);
                });
            }
        }
        Ok(())
    }

    fn count(&self, more: u64) {
        let mut s = self.state.lock().unwrap();
        s.gone += more;
        self.progress.set(s.gone);
    }
}
