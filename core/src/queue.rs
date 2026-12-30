//! Transfers whole selections in the background, a few files at a time.
//!
//! An [`Order`] is first prepared: folders are searched, files that already exist lead to a question, missing folders
//! are created. Only then its files become [`Job`]s. Preparing uses the connection of the [`Browser`], so questions
//! come at once, even while something big is being transferred.
//!
//! Every [`Hand`] has a connection of its own. The first one begins, and as long as there is more to do, one after the
//! other joins in. If the server does not want that many, it stays with those that are there.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use tokio::runtime::Handle;
use tokio::sync::{watch, Notify};

use crate::pack::{self, Fate, Pack, Part};
use crate::path::{is_safe_name, join};
use crate::{local, Browser, Connector, Download, Entry, Error, Kind, Line, Progress, Result, Upload};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Up,
    Down,
}

/// What the user wants to have transferred, and into which folder.
#[derive(Debug, Clone)]
pub enum Order {
    Up { what: Vec<PathBuf>, to: String },
    /// `what` is part of a listing of `from`.
    Down { from: String, what: Vec<Entry>, to: PathBuf },
    /// What was picked from a [`Comparison`].
    Picked(Picked),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Missing on the other side.
    New,
    Changed,
    /// Also changed, but the one on the other side is newer.
    Older,
}

/// A file that is not the same on both sides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// Relative to the folders that were compared.
    pub path: String,
    pub size: Option<u64>,
    pub change: Change,
}

/// What an order would really have to transfer.
#[derive(Debug, Clone)]
pub struct Comparison {
    /// Sorted by path.
    pub differences: Vec<Difference>,
    found: Gathered,
}

/// Replaces without asking, because this was decided when looking at the differences.
#[derive(Debug, Clone)]
pub struct Picked(Box<Gathered>);

impl Comparison {
    /// An order for the differences that `keep` agrees to.
    pub fn pick(mut self, keep: impl Fn(&Difference) -> bool) -> Order {
        let kept: HashSet<&str> = self.differences.iter().filter(|d| keep(d)).map(|d| d.path.as_str()).collect();
        self.found.search.files.retain(|f| kept.contains(f.path().as_str()));
        // Folders that nothing goes into are not needed either.
        let files = &self.found.search.files;
        self.found.missing.retain(|m| files.iter().any(|f| f.folder == *m || f.folder.strip_prefix(m.as_str()).is_some_and(|r| r.starts_with('/'))));
        Order::Picked(Picked(Box::new(self.found)))
    }
}

#[derive(Debug, Clone)]
pub enum State {
    Waiting,
    Running,
    Done,
    /// By the user. Can go on.
    Stopped,
    /// Because the user wanted it, or because it is nothing that can be transferred.
    Skipped,
    Failed(Arc<Error>),
}

impl State {
    pub fn is_active(&self) -> bool {
        matches!(self, State::Waiting | State::Running)
    }
}

/// One file, for display.
#[derive(Debug, Clone)]
pub struct Job {
    /// Counts up across all queues.
    pub id: u64,
    pub direction: Direction,
    pub name: String,
    /// The folder it goes to.
    pub to: String,
    pub size: Option<u64>,
    pub done: u64,
    pub state: State,
    /// Whether [`Queue::retry`] makes sense.
    pub can_retry: bool,
}

/// Everything since the queue last had nothing to do.
#[derive(Debug, Clone, Default)]
pub struct Summary {
    /// Without those that were skipped.
    pub files: usize,
    /// Neither waiting nor running any more.
    pub finished: usize,
    pub done: u64,
    pub total: u64,
    pub ups: usize,
    pub active: usize,
    pub stopped: usize,
    pub failed: usize,
    /// The first one that failed.
    pub trouble: Option<(String, Arc<Error>)>,
    /// Orders that are being prepared.
    pub preparing: usize,
    /// The connection is gone, and the queue tries to get it back.
    pub lost: bool,
}

impl Summary {
    pub fn is_busy(&self) -> bool {
        self.active > 0 || self.preparing > 0
    }
}

/// There already is a file with this name.
#[derive(Debug, Clone)]
pub struct Clash {
    pub direction: Direction,
    pub name: String,
    pub old: (Option<u64>, Option<SystemTime>),
    pub new: (Option<u64>, Option<SystemTime>),
    /// There are more of them, so it makes sense to offer an answer for all.
    pub more: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Replace,
    KeepBoth,
    Skip,
}

#[async_trait]
pub trait Ask: Send + Sync {
    /// The answer, and whether it is meant for all others of this order. `None` calls the whole order off.
    async fn clash(&self, clash: Clash) -> Option<(Answer, bool)>;
    /// Whether to send so many small files as an archive, which the server is able to unpack. `None` calls the order off.
    async fn archive(&self, _files: usize) -> Option<bool> {
        Some(false)
    }
}

enum Work {
    Up(Upload),
    Down(Download),
}

impl Work {
    async fn run(&mut self, line: &mut Line, progress: &Progress) -> Result<()> {
        match self {
            Work::Up(u) => u.run(line, progress).await,
            Work::Down(d) => d.run(line, progress).await,
        }
    }

    fn has_leftovers(&self) -> bool {
        match self {
            Work::Up(u) => u.has_leftovers(),
            Work::Down(d) => d.has_leftovers(),
        }
    }

    async fn discard(&mut self, line: &mut Line) -> Result<()> {
        match self {
            Work::Up(u) => u.discard(line).await,
            Work::Down(d) => d.discard().await,
        }
    }
}

/// Unfinished files that nobody wants any more.
enum Rubbish {
    File(Work),
    Pack(Pack),
}

struct Item {
    id: u64,
    batch: u64,
    direction: Direction,
    name: String,
    to: String,
    source: Source,
    size: Option<u64>,
    state: State,
    progress: Progress,
    overwrite: bool,
    /// Folders on the server or here that could not be created and are needed first.
    folders: Vec<String>,
    /// What was begun. `None` before the first try and while it is running.
    work: Option<Work>,
    /// May go into an archive that is unpacked in this folder, with these permissions.
    pack: Option<(Arc<str>, u32)>,
}

#[derive(Debug, Clone)]
enum Source {
    Here(PathBuf),
    There(String),
    /// Nothing that can be transferred.
    Nothing,
}

impl Item {
    fn work(&mut self) -> Option<Work> {
        self.work.take().or_else(|| match &self.source {
            Source::Here(from) => Some(Work::Up(Upload::new(from, join(&self.to, &self.name), self.overwrite))),
            Source::There(from) => Some(Work::Down(Download::new(from, Path::new(&self.to).join(&self.name), self.overwrite))),
            Source::Nothing => None,
        })
    }

    /// No two of them at a time may have the same.
    fn target(&self) -> (Direction, String, String) {
        (self.direction, self.to.clone(), self.name.clone())
    }

    fn can_retry(&self) -> bool {
        matches!(self.state, State::Stopped | State::Failed(_)) && !matches!(self.source, Source::Nothing)
    }
}

/// One connection and whoever works with it.
struct Hand {
    id: u64,
    doing: Doing,
    /// Its connection is gone, and it tries to get it back.
    lost: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Doing {
    /// Not the first one, and not connected yet.
    Joining,
    Waiting,
    Working,
    Sweeping,
}

/// What most servers allow. More hardly gets faster.
const HANDS: usize = 4;

struct Data {
    items: Vec<Item>,
    batch: u64,
    /// The orders that are being prepared.
    preparing: Vec<(u64, Progress)>,
    rubbish: VecDeque<Rubbish>,
    hands: Vec<Hand>,
    /// How many connections the server allows, as far as we know.
    limit: usize,
    /// It has said so itself, so it is not asked again.
    refused: bool,
}

struct Inner {
    connector: Arc<Connector>,
    browser: Arc<Browser>,
    ask: Arc<dyn Ask>,
    runtime: Handle,
    pauses: Option<Vec<Duration>>,
    /// As many as there may ever be.
    hands: usize,
    data: Mutex<Data>,
    wake: Notify,
    changed: watch::Sender<u64>,
}

/// The transfers of one server.
#[derive(Clone)]
pub struct Queue(Arc<Inner>);

/// How long the connection stays open when there is nothing to do.
const LINGER: Duration = Duration::from_secs(20);

fn next_id() -> u64 {
    static IDS: AtomicU64 = AtomicU64::new(1);
    IDS.fetch_add(1, Ordering::Relaxed)
}

impl Queue {
    pub fn new(browser: Arc<Browser>, ask: Arc<dyn Ask>, runtime: Handle) -> Queue {
        Queue::make(browser, ask, runtime, None, HANDS)
    }

    /// How often and how fast to reconnect, and with how many connections. For tests.
    #[doc(hidden)]
    pub fn with_pauses(browser: Arc<Browser>, ask: Arc<dyn Ask>, runtime: Handle, pauses: Vec<Duration>, hands: usize) -> Queue {
        Queue::make(browser, ask, runtime, Some(pauses), hands)
    }

    fn make(browser: Arc<Browser>, ask: Arc<dyn Ask>, runtime: Handle, pauses: Option<Vec<Duration>>, hands: usize) -> Queue {
        let data = Data { items: Vec::new(), batch: 0, preparing: Vec::new(), rubbish: VecDeque::new(), hands: Vec::new(), limit: hands, refused: false };
        Queue(Arc::new(Inner { connector: browser.connector().clone(), browser, ask, runtime, pauses, hands, data: Mutex::new(data), wake: Notify::new(), changed: watch::Sender::new(0) }))
    }

    /// Tells whenever something other than the plain progress has changed.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.0.changed.subscribe()
    }

    /// Prepares an order and puts its files at the end. Fails if it cannot be prepared at all; trouble with single
    /// files shows in their state.
    pub async fn add(&self, order: Order) -> Result<()> {
        let (id, progress) = (next_id(), Progress::default());
        self.0.change(|d| {
            if !d.is_busy() {
                d.begin(id, self.0.hands);
            }
            d.preparing.push((id, progress.clone()));
        });
        let result = self.0.prepare(order, &progress).await;
        let result = self.0.change(|d| {
            d.preparing.retain(|(i, _)| *i != id);
            let batch = d.batch;
            result.map(|items| d.items.extend(items.into_iter().map(|i| Item { batch, ..i })))
        });
        self.0.start();
        match result {
            Err(Error::Cancelled) => Ok(()),
            result => result,
        }
    }

    /// Finds out what an order would have to transfer, without doing it. `progress` counts what was looked at.
    pub async fn compare(&self, order: Order, progress: &Progress) -> Result<Comparison> {
        tokio::select! {
            _ = progress.cancelled() => Err(Error::Cancelled),
            r = self.0.compare(order, progress) => r,
        }
    }

    /// Everything, in the order in which it was added.
    pub fn jobs(&self) -> Vec<Job> {
        let data = self.0.data();
        data.items.iter().map(|i| Job { id: i.id, direction: i.direction, name: i.name.clone(), to: i.to.clone(), size: i.size, done: i.progress.done(), state: i.state.clone(), can_retry: i.can_retry() }).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.data().items.is_empty()
    }

    pub fn summary(&self) -> Summary {
        let data = self.0.data();
        let mut s = Summary { preparing: data.preparing.len(), lost: data.is_lost(), ..Default::default() };
        for i in data.items.iter().filter(|i| i.batch == data.batch && !matches!(i.state, State::Skipped)) {
            let size = i.size.unwrap_or(0);
            s.files += 1;
            s.total = s.total.saturating_add(size);
            s.done = s.done.saturating_add(if matches!(i.state, State::Done) { size } else { i.progress.done().min(size) });
            s.ups += usize::from(i.direction == Direction::Up);
            match &i.state {
                State::Waiting | State::Running => s.active += 1,
                State::Stopped => s.stopped += 1,
                State::Failed(e) => {
                    s.failed += 1;
                    if s.trouble.is_none() {
                        s.trouble = Some((i.name.clone(), e.clone()));
                    }
                }
                _ => {}
            }
        }
        s.finished = s.files - s.active;
        s
    }

    pub fn is_busy(&self) -> bool {
        self.0.data().is_busy()
    }

    pub fn stop(&self, id: u64) {
        self.0.change(|d| d.items.iter_mut().filter(|i| i.id == id).for_each(stop));
    }

    /// Stops everything, also what is still being prepared.
    pub fn stop_all(&self) {
        self.0.change(|d| {
            d.preparing.iter().for_each(|(_, p)| p.cancel());
            d.items.iter_mut().for_each(stop);
        });
    }

    /// Goes on with a file where it stopped.
    pub fn retry(&self, id: u64) {
        self.again(|i| i.id == id);
    }

    /// Goes on with everything of late that was stopped or has failed.
    pub fn retry_all(&self) {
        let batch = self.0.data().batch;
        self.again(|i| i.batch == batch);
    }

    fn again(&self, which: impl Fn(&Item) -> bool) {
        self.0.change(|d| {
            let batch = if d.is_busy() { d.batch } else { next_id() };
            let fresh = !d.is_busy();
            for i in d.items.iter_mut().filter(|i| i.can_retry() && which(i)) {
                (i.state, i.progress, i.batch) = (State::Waiting, Progress::default(), batch);
                d.batch = batch;
            }
            if fresh {
                d.begin(d.batch, self.0.hands);
            }
        });
        self.0.start();
    }

    /// Takes everything off the list that is not waiting or running. Unfinished files are deleted.
    pub fn clear(&self) {
        self.0.change(|d| {
            let (stay, go): (Vec<_>, Vec<_>) = std::mem::take(&mut d.items).into_iter().partition(|i| i.state.is_active());
            d.items = stay;
            d.rubbish.extend(go.into_iter().filter_map(|i| i.work).filter(Work::has_leftovers).map(Rubbish::File));
        });
        self.0.start();
    }

    /// Stops everything and cleans up behind it. Takes as long as the server needs, so set a limit.
    pub async fn finish(&self) {
        let mut changes = self.changes();
        self.stop_all();
        while self.is_busy() {
            let _ = changes.changed().await;
        }
        self.clear();
        while !self.0.data().is_clean() {
            let _ = changes.changed().await;
        }
    }
}

fn stop(item: &mut Item) {
    match item.state {
        State::Waiting => item.state = State::Stopped,
        // The worker sets the state when it has really stopped.
        State::Running => item.progress.cancel(),
        _ => {}
    }
}

impl Data {
    fn is_busy(&self) -> bool {
        !self.preparing.is_empty() || self.items.iter().any(|i| i.state.is_active())
    }

    fn is_clean(&self) -> bool {
        self.rubbish.is_empty() && !self.hands.iter().any(|h| h.doing == Doing::Sweeping)
    }

    /// Everything from now on belongs together.
    fn begin(&mut self, batch: u64, hands: usize) {
        self.batch = batch;
        if !self.refused {
            self.limit = hands;
        }
    }

    /// As long as one connection works, things go on.
    fn is_lost(&self) -> bool {
        let mut busy = self.hands.iter().filter(|h| h.doing == Doing::Working).peekable();
        busy.peek().is_some() && busy.all(|h| h.lost.load(Ordering::Relaxed))
    }

    fn is_waiting(&self) -> bool {
        self.items.iter().any(|i| matches!(i.state, State::Waiting))
    }

    fn set(&mut self, hand: u64, doing: Doing) {
        self.hands.iter_mut().filter(|h| h.id == hand).for_each(|h| h.doing = doing);
    }

    /// Small files that can go together, beginning with the one at `first`.
    fn gather(&mut self, first: usize, mut busy: HashSet<(Direction, String, String)>) -> Option<Pack> {
        let (base, mode) = self.items[first].pack.clone()?;
        let fits = |i: &Item| matches!(i.state, State::Waiting) && i.pack.as_ref().is_some_and(|(b, m)| *b == base && *m == mode);
        // Everybody gets a share, but not one that is too small to be worth it.
        let share = (self.items[first..].iter().filter(|i| fits(i)).count() / self.limit.max(1)).clamp(pack::WORTH / 2, pack::FILES);
        let (mut parts, mut bytes) = (Vec::new(), 0);
        for i in &mut self.items[first..] {
            if parts.len() == share || bytes >= pack::BYTES {
                break;
            }
            let Source::Here(from) = &i.source else { continue };
            if !fits(i) || !busy.insert(i.target()) {
                continue;
            }
            bytes += i.size.unwrap_or(0);
            parts.push(Part::new(i.id, from.clone(), join(&i.to, &i.name), i.overwrite, i.progress.clone()));
            i.state = State::Running;
        }
        Some(Pack::new(&base, mode, parts))
    }
}

// ---- Transferring

enum Next {
    File { id: u64, work: Work, progress: Progress, folders: Vec<String> },
    Pack(Pack),
    Rubbish(Rubbish),
    Nothing,
}

impl Inner {
    fn data(&self) -> MutexGuard<'_, Data> {
        self.data.lock().unwrap()
    }

    fn change<T>(&self, f: impl FnOnce(&mut Data) -> T) -> T {
        let result = f(&mut self.data());
        self.changed.send_modify(|n| *n += 1);
        result
    }

    /// Makes sure that somebody works on it.
    fn start(self: &Arc<Self>) {
        let mut data = self.data();
        if data.hands.iter().all(|h| h.doing == Doing::Joining) && (!data.rubbish.is_empty() || data.is_waiting()) {
            self.hire(&mut data, Doing::Waiting);
        }
        drop(data);
        self.wake.notify_one();
    }

    /// There may be work for one more.
    fn call_for_help(self: &Arc<Self>) {
        let mut data = self.data();
        if !data.is_waiting() {
            return;
        }
        if data.hands.iter().any(|h| h.doing == Doing::Waiting) {
            self.wake.notify_one();
        } else if data.hands.len() < data.limit && !data.hands.iter().any(|h| h.doing == Doing::Joining) {
            self.hire(&mut data, Doing::Joining);
        }
    }

    fn hire(self: &Arc<Self>, data: &mut Data, doing: Doing) {
        let mut line = Line::new(self.connector.clone());
        if let Some(pauses) = &self.pauses {
            line = line.with_pauses(pauses.clone());
        }
        let id = next_id();
        data.hands.push(Hand { id, doing, lost: line.lost() });
        self.runtime.spawn(self.clone().work(id, line, doing == Doing::Joining));
    }

    fn next(&self, me: u64) -> Next {
        self.change(|d| {
            let busy: HashSet<_> = d.items.iter().filter(|i| matches!(i.state, State::Running)).map(Item::target).collect();
            // Two files for the same place come one after the other.
            if let Some(at) = d.items.iter().position(|i| matches!(i.state, State::Waiting) && (busy.is_empty() || !busy.contains(&i.target()))) {
                d.set(me, Doing::Working);
                if let Some(pack) = d.gather(at, busy) {
                    return Next::Pack(pack);
                }
                let i = &mut d.items[at];
                if let Some(work) = i.work() {
                    i.state = State::Running;
                    return Next::File { id: i.id, work, progress: i.progress.clone(), folders: i.folders.clone() };
                }
            }
            match d.rubbish.pop_front() {
                Some(rubbish) => {
                    d.set(me, Doing::Sweeping);
                    Next::Rubbish(rubbish)
                }
                None => {
                    d.set(me, Doing::Waiting);
                    Next::Nothing
                }
            }
        })
    }

    async fn work(self: Arc<Self>, me: u64, mut line: Line, joining: bool) {
        if joining {
            // Before taking anything on: if the server has enough of us, nobody needs to notice.
            if let Err(e) = line.remote().await {
                self.change(|d| {
                    d.hands.retain(|h| h.id != me);
                    d.limit = d.hands.len().max(1);
                    d.refused = !e.is_transient();
                });
                return self.start();
            }
        }
        loop {
            match self.next(me) {
                Next::File { id, mut work, progress, folders } => {
                    self.get_going(&mut line, async { progress.cancelled().await }).await;
                    let result = self.transfer(&mut line, id, &mut work, &progress, &folders).await;
                    if self.settle(me, id, work, result) {
                        break;
                    }
                }
                Next::Pack(mut pack) => {
                    self.get_going(&mut line, std::future::pending()).await;
                    let result = pack.run(&mut line).await;
                    if self.settle_pack(me, pack, result) {
                        break;
                    }
                }
                Next::Rubbish(rubbish) => {
                    // If it does not work, a hidden file stays behind. That is no reason to bother anybody.
                    let _ = match rubbish {
                        Rubbish::File(mut work) => work.discard(&mut line).await,
                        Rubbish::Pack(mut pack) => pack.discard(&mut line).await,
                    };
                }
                Next::Nothing => {
                    if tokio::time::timeout(LINGER, self.wake.notified()).await.is_err() {
                        let mut data = self.data();
                        if data.rubbish.is_empty() && !data.is_waiting() {
                            data.hands.retain(|h| h.id != me);
                            break;
                        }
                    }
                }
            }
        }
        line.close().await;
        // Whatever came in while this one was leaving.
        self.start();
    }

    /// Others join in only once a connection is there. The first one must not have to compete with them for it.
    async fn get_going(self: &Arc<Self>, line: &mut Line, called_off: impl Future<Output = ()>) {
        if !line.is_open() {
            tokio::select! {
                _ = called_off => return,
                // If this fails, the transfer itself tries again and tells about it.
                r = line.remote() => if r.is_err() { return },
            }
        }
        self.call_for_help();
    }

    async fn transfer(&self, line: &mut Line, id: u64, work: &mut Work, progress: &Progress, folders: &[String]) -> Result<()> {
        for folder in folders {
            let made = match work {
                Work::Up(_) => line.remote().await?.create_folder(folder).await,
                Work::Down(_) => local::create_folder(Path::new(folder)),
            };
            match made {
                Ok(()) | Err(Error::Exists) => {}
                Err(e) => return Err(e),
            }
        }
        match work.run(line, progress).await {
            Err(Error::Exists) => {}
            result => return result,
        }
        // Somebody else has put a file there since we looked.
        let (direction, name, to, source) = {
            let data = self.data();
            let i = data.items.iter().find(|i| i.id == id).expect("a running one stays");
            (i.direction, i.name.clone(), i.to.clone(), i.source.clone())
        };
        let side = Side::of(direction, &to, &self.browser);
        let there = names(side.list("").await?);
        let new = match &source {
            Source::Here(p) => local::describe(p)?,
            Source::There(p) => self.browser.stat(p).await?,
            Source::Nothing => return Err(Error::Exists),
        };
        let Some(old) = there.get(&name).filter(|e| e.kind == Kind::File) else { return Err(Error::Exists) };
        let clash = Clash { direction, name: name.clone(), old: (old.size, old.modified), new: (new.size, new.modified), more: false };
        let answer = tokio::select! {
            _ = progress.cancelled() => return Err(Error::Cancelled),
            a = self.ask.clash(clash) => a,
        };
        match answer {
            None => return Err(Error::Cancelled),
            Some((Answer::Skip, _)) => {
                let _ = work.discard(line).await;
                self.change(|d| d.items.iter_mut().filter(|i| i.id == id).for_each(|i| i.state = State::Skipped));
                return Ok(());
            }
            Some((Answer::Replace, _)) => match work {
                Work::Up(u) => u.overwrite(),
                Work::Down(d) => d.overwrite(),
            },
            Some((Answer::KeepBoth, _)) => {
                let _ = work.discard(line).await;
                let name = free_name(&name, |n| there.contains_key(n));
                *work = self.change(|d| {
                    let i = d.items.iter_mut().find(|i| i.id == id).expect("a running one stays");
                    i.name = name;
                    i.work().expect("has a source")
                });
            }
        }
        work.run(line, progress).await
    }

    /// Returns whether this one should leave, because others get along better with the server.
    fn settle(&self, me: u64, id: u64, work: Work, result: Result<()>) -> bool {
        self.change(|d| {
            let Some(at) = d.items.iter().position(|i| i.id == id) else { return false };
            let leave = matches!(&result, Err(e) if e.is_about_connection()) && d.leave(me);
            let item = &mut d.items[at];
            item.state = match result {
                Ok(()) if matches!(item.state, State::Skipped) => State::Skipped,
                Ok(()) => {
                    // The size may only have become known now.
                    item.size = Some(item.progress.done());
                    State::Done
                }
                Err(Error::Cancelled) => State::Stopped,
                Err(_) if leave => if item.progress.is_cancelled() { State::Stopped } else { State::Waiting },
                Err(e) => State::Failed(Arc::new(e)),
            };
            if !matches!(item.state, State::Done | State::Skipped) {
                item.work = Some(work);
            }
            if let State::Failed(e) = item.state.clone() {
                d.give_up(&e);
            }
            leave
        })
    }

    fn settle_pack(&self, me: u64, mut pack: Pack, result: Result<()>) -> bool {
        self.change(|d| {
            let leave = matches!(&result, Err(e) if e.is_about_connection()) && d.leave(me);
            let trouble = result.err().map(Arc::new);
            let mut parts: HashMap<u64, Part> = std::mem::take(&mut pack.parts).into_iter().map(|p| (p.id, p)).collect();
            for item in &mut d.items {
                let Some(part) = parts.remove(&item.id) else { continue };
                item.state = match &trouble {
                    _ if part.fate == Fate::Placed => {
                        item.size = Some(item.progress.done());
                        State::Done
                    }
                    _ if item.progress.is_cancelled() => State::Stopped,
                    Some(e) if e.is_about_connection() && !leave => State::Failed(e.clone()),
                    _ => State::Waiting,
                };
                if matches!(item.state, State::Waiting) {
                    item.progress.set(0);
                    // The usual way finds out what is wrong, if anything is.
                    item.pack = item.pack.take().filter(|_| leave && part.fate == Fate::Open);
                }
            }
            if let Some(e) = trouble.filter(|_| !leave) {
                d.give_up(&e);
            }
            if pack.has_leftovers() {
                d.rubbish.push_back(Rubbish::Pack(pack));
            }
            leave
        })
    }
}

impl Data {
    /// A connection is gone for good. If others are left, they do the rest.
    fn leave(&mut self, me: u64) -> bool {
        if !self.hands.iter().any(|h| h.id != me && h.doing != Doing::Joining) {
            return false;
        }
        self.hands.retain(|h| h.id != me);
        self.limit = self.hands.len();
        true
    }

    /// Without a connection, the others would only fail one after the other.
    fn give_up(&mut self, e: &Arc<Error>) {
        if e.is_about_connection() {
            self.items.iter_mut().filter(|i| matches!(i.state, State::Waiting)).for_each(|i| i.state = State::Failed(e.clone()));
        }
    }
}

// ---- Preparing

/// The side things are copied to.
enum Side {
    Here(PathBuf),
    There(Arc<Browser>, String),
}

impl Side {
    fn of(direction: Direction, to: &str, browser: &Arc<Browser>) -> Side {
        match direction {
            Direction::Up => Side::There(browser.clone(), to.into()),
            Direction::Down => Side::Here(to.into()),
        }
    }

    fn path(&self, relative: &str) -> String {
        let base = match self {
            Side::Here(p) => p.to_str().expect("made from text"),
            Side::There(_, p) => p,
        };
        if relative.is_empty() { base.to_string() } else { join(base, relative) }
    }

    async fn list(&self, relative: &str) -> Result<Vec<Entry>> {
        let path = self.path(relative);
        match self {
            Side::Here(_) => blocking(move || local::list(Path::new(&path))).await,
            Side::There(b, _) => b.list(&path).await,
        }
    }

    async fn create_folder(&self, relative: &str) -> Result<()> {
        let path = self.path(relative);
        match self {
            Side::Here(_) => blocking(move || local::create_folder(Path::new(&path))).await,
            Side::There(b, _) => b.create_folder(&path).await,
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.expect("does not panic")
}

/// Something that was found, with the folder it goes to relative to the target.
#[derive(Debug, Clone)]
struct Found {
    folder: String,
    entry: Entry,
    source: Source,
    /// Why it cannot be transferred.
    problem: Option<Arc<Error>>,
}

impl Found {
    /// Relative to the target.
    fn path(&self) -> String {
        if self.folder.is_empty() { self.entry.name.clone() } else { join(&self.folder, &self.entry.name) }
    }
}

/// Both sides of an order.
#[derive(Debug, Clone)]
struct Gathered {
    direction: Direction,
    to: String,
    search: Search,
    /// What is already there, by folder, as far as it matters.
    there: HashMap<String, HashMap<String, Entry>>,
    /// Folders that have to be created.
    missing: Vec<String>,
    /// Folders in whose place there is a file.
    blocked: HashSet<String>,
}

#[derive(Debug, Clone, Default)]
struct Search {
    /// Relative to the target, every folder after the one it is in.
    folders: Vec<String>,
    files: Vec<Found>,
}

impl Search {
    /// Notes one entry. Returns the folder to go on in, if it is one.
    fn note(&mut self, folder: &str, entry: Entry, source: Source, top: bool) -> Option<String> {
        if !is_safe_name(&entry.name) {
            self.files.push(Found { folder: folder.into(), entry, source: Source::Nothing, problem: Some(Arc::new(Error::BadName)) });
            return None;
        }
        match entry.kind {
            // A link to a folder may lead in circles, so only one that was chosen by hand is followed.
            Kind::Folder if entry.link.is_none() || top => {
                let own = if folder.is_empty() { entry.name } else { join(folder, &entry.name) };
                self.folders.push(own.clone());
                Some(own)
            }
            Kind::File => {
                self.files.push(Found { folder: folder.into(), entry, source, problem: None });
                None
            }
            _ => {
                self.files.push(Found { folder: folder.into(), entry, source: Source::Nothing, problem: None });
                None
            }
        }
    }
}

/// Deeper than anything sensible. Servers that show links as folders could otherwise lead in circles.
pub(crate) const DEEP: usize = 60;

fn search_here(what: Vec<PathBuf>, progress: &Progress) -> Result<Search> {
    let mut search = Search::default();
    let mut pile = Vec::new();
    for path in what {
        let entry = local::describe(&path)?;
        pile.extend(search.note("", entry, Source::Here(path.clone()), true).map(|own| (path, own)));
    }
    while let Some((path, own)) = pile.pop() {
        if progress.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let inside = local::list(&path)?;
        progress.set(progress.done() + inside.len() as u64);
        for entry in inside {
            let path = path.join(&entry.name);
            pile.extend(search.note(&own, entry, Source::Here(path.clone()), false).map(|own| (path, own)));
        }
    }
    Ok(search)
}

async fn search_there(browser: &Browser, from: String, what: Vec<Entry>, progress: &Progress) -> Result<Search> {
    let mut search = Search::default();
    let mut pile = Vec::new();
    for entry in what {
        let path = join(&from, &entry.name);
        pile.extend(search.note("", entry, Source::There(path.clone()), true).map(|own| (path, own)));
    }
    while let Some((path, own)) = pile.pop() {
        if progress.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if own.matches('/').count() > DEEP {
            return Err(Error::Server("the folders lead in circles".into()));
        }
        if search.files.len() + search.folders.len() > crate::sftp::MANY {
            return Err(Error::Server("the folder never ends".into()));
        }
        let inside = browser.list(&path).await?;
        progress.set(progress.done() + inside.len() as u64);
        for entry in inside {
            let path = join(&path, &entry.name);
            pile.extend(search.note(&own, entry, Source::There(path.clone()), false).map(|own| (path, own)));
        }
    }
    Ok(search)
}

fn names(entries: Vec<Entry>) -> HashMap<String, Entry> {
    entries.into_iter().map(|e| (e.name.clone(), e)).collect()
}

fn split(relative: &str) -> (&str, &str) {
    relative.rsplit_once('/').unwrap_or(("", relative))
}

/// As far as a time without its zone can be off.
const ZONES: Duration = Duration::from_secs(14 * 3600);
/// Some keep only every other second.
const COARSE: Duration = Duration::from_secs(2);

/// Whether `new` has to be transferred if `old` is already there.
fn change(new: &Entry, old: &Entry, slack: Duration) -> Option<Change> {
    let sizes = matches!((new.size, old.size), (Some(a), Some(b)) if a != b);
    // By how much the first one is later.
    let later = |a: &Entry, b: &Entry| a.modified?.duration_since(b.modified?).ok();
    if sizes {
        let older = later(old, new).is_some_and(|d| d > COARSE + slack);
        return Some(if older { Change::Older } else { Change::Changed });
    }
    let newer = match later(new, old) {
        Some(d) => d + slack > COARSE,
        None => later(old, new).is_some_and(|d| d < slack),
    };
    // Without any time and size there is nothing to go by.
    (newer || new.size.is_none() || old.size.is_none()).then_some(Change::Changed)
}

/// `photo.jpg` becomes `photo (2).jpg`.
pub(crate) fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let (stem, end) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    // archive.tar.gz
    let (stem, end) = match stem.strip_suffix(".tar") {
        Some(stem) if !stem.is_empty() => name.split_at(stem.len()),
        _ => (stem, end),
    };
    (2..).map(|n| format!("{stem} ({n}){end}")).find(|n| !taken(n)).expect("numbers do not run out")
}

impl Inner {
    async fn prepare(self: &Arc<Self>, order: Order, progress: &Progress) -> Result<Vec<Item>> {
        tokio::select! {
            _ = progress.cancelled() => Err(Error::Cancelled),
            r = self.plan(order, progress) => r,
        }
    }

    /// Looks at both sides.
    async fn gather(&self, order: Order, progress: &Progress) -> Result<Gathered> {
        let (direction, to, search) = match order {
            Order::Up { what, to } => {
                let p = progress.clone();
                (Direction::Up, to, blocking(move || search_here(what, &p)).await?)
            }
            Order::Down { from, what, to } => {
                let to = to.to_str().ok_or(Error::BadName)?.to_string();
                (Direction::Down, to, search_there(&self.browser, from, what, progress).await?)
            }
            Order::Picked(Picked(found)) => return Ok(*found),
        };
        let side = Side::of(direction, &to, &self.browser);
        let mut there = HashMap::from([(String::new(), names(side.list("").await?))]);
        let mut missing = Vec::new();
        let mut blocked = HashSet::new();
        for folder in &search.folders {
            let (above, name) = split(folder);
            if blocked.contains(above) {
                blocked.insert(folder.clone());
                continue;
            }
            match there.get(above).and_then(|t| t.get(name)).map(|e| e.kind) {
                Some(Kind::Folder) => {
                    let inside = side.list(folder).await?;
                    progress.set(progress.done() + inside.len() as u64);
                    there.insert(folder.clone(), names(inside));
                }
                Some(_) => {
                    blocked.insert(folder.clone());
                }
                None => missing.push(folder.clone()),
            }
        }
        Ok(Gathered { direction, to, search, there, missing, blocked })
    }

    async fn compare(&self, order: Order, progress: &Progress) -> Result<Comparison> {
        let mut found = self.gather(order, progress).await?;
        // Without precise times, what could be newer counts as changed. Once too often is better than never.
        let slack = if self.browser.lists_time().await? { Duration::ZERO } else { ZONES };
        let Gathered { search, there, blocked, .. } = &mut found;
        let mut differences = Vec::new();
        search.files.retain(|f| {
            if f.problem.is_some() || matches!(f.source, Source::Nothing) || blocked.contains(&f.folder) {
                return false;
            }
            let change = match there.get(&f.folder).and_then(|t| t.get(&f.entry.name)) {
                None => Some(Change::New),
                Some(old) if old.kind == Kind::File => change(&f.entry, old, slack),
                Some(_) => None,
            };
            differences.extend(change.map(|change| Difference { path: f.path(), size: f.entry.size, change }));
            change.is_some()
        });
        differences.sort_by_cached_key(|d| (d.path.to_lowercase(), d.path.clone()));
        Ok(Comparison { differences, found })
    }

    async fn plan(self: &Arc<Self>, order: Order, progress: &Progress) -> Result<Vec<Item>> {
        let decided = matches!(order, Order::Picked(_));
        let Gathered { direction, to, search, there, missing, blocked } = self.gather(order, progress).await?;
        let side = Side::of(direction, &to, &self.browser);
        // What is still on its way there counts, too.
        let coming: HashMap<(String, String), Option<u64>> = self.data().items.iter().filter(|i| i.direction == direction && i.state.is_active()).map(|i| ((i.to.clone(), i.name.clone()), i.size)).collect();

        let item = |found: &Found, name: String, overwrite: bool, state: State| Item {
            id: next_id(),
            batch: 0,
            direction,
            name,
            to: side.path(&found.folder),
            source: found.source.clone(),
            size: found.entry.size,
            state,
            progress: Progress::default(),
            overwrite,
            folders: Vec::new(),
            work: None,
            pack: None,
        };
        let old = |found: &Found| {
            let on_the_way = coming.get(&(side.path(&found.folder), found.entry.name.clone())).map(|size| (Kind::File, *size, None));
            on_the_way.or_else(|| there.get(&found.folder).and_then(|t| t.get(&found.entry.name)).map(|e| (e.kind, e.size, e.modified)))
        };
        let mut clashes = search.files.iter().filter(|f| f.problem.is_none() && !matches!(f.source, Source::Nothing) && !blocked.contains(&f.folder) && matches!(old(f), Some((Kind::File, ..)))).count();
        let mut for_all = decided.then_some(Answer::Replace);
        // Names this order takes, so that two copies do not get the same one.
        let mut taken: HashSet<(String, String)> = search.files.iter().map(|f| (f.folder.clone(), f.entry.name.clone())).collect();
        let mut items = Vec::new();
        for folder in blocked.iter().filter(|b| !blocked.contains(split(b).0)) {
            let (above, name) = split(folder);
            let entry = Entry { name: name.into(), kind: Kind::Folder, link: None, size: None, modified: None, mode: None };
            let found = Found { folder: above.into(), entry, source: Source::Nothing, problem: None };
            items.push(item(&found, name.into(), false, State::Failed(Arc::new(Error::Exists))));
        }
        for mut found in search.files {
            if blocked.contains(&found.folder) {
                continue;
            }
            let name = found.entry.name.clone();
            if let Some(problem) = found.problem.take() {
                items.push(item(&found, name, false, State::Failed(problem)));
                continue;
            }
            if matches!(found.source, Source::Nothing) {
                items.push(item(&found, name, false, State::Skipped));
                continue;
            }
            let (size, modified) = match old(&found) {
                None => {
                    items.push(item(&found, name, false, State::Waiting));
                    continue;
                }
                Some((Kind::File, size, modified)) => (size, modified),
                Some(_) => {
                    items.push(item(&found, name, false, State::Failed(Arc::new(Error::Exists))));
                    continue;
                }
            };
            clashes -= 1;
            let answer = match for_all {
                Some(answer) => answer,
                None => {
                    let clash = Clash { direction, name: name.clone(), old: (size, modified), new: (found.entry.size, found.entry.modified), more: clashes > 0 };
                    let (answer, all) = self.ask.clash(clash).await.ok_or(Error::Cancelled)?;
                    for_all = all.then_some(answer);
                    answer
                }
            };
            items.push(match answer {
                Answer::Replace => item(&found, name, true, State::Waiting),
                Answer::Skip => item(&found, name, false, State::Skipped),
                Answer::KeepBoth => {
                    let path = side.path(&found.folder);
                    let name = free_name(&name, |n| {
                        there.get(&found.folder).is_some_and(|t| t.contains_key(n)) || taken.contains(&(found.folder.clone(), n.into())) || coming.contains_key(&(path.clone(), n.into()))
                    });
                    taken.insert((found.folder.clone(), name.clone()));
                    item(&found, name, false, State::Waiting)
                }
            });
        }

        if direction == Direction::Up {
            self.suggest_archive(&to, &mut items).await?;
        }

        // Only now, so that calling it off leaves nothing behind.
        let mut refused: HashMap<String, Arc<Error>> = HashMap::new();
        for folder in &missing {
            let (above, name) = split(folder);
            let error = match refused.get(above) {
                Some(e) => e.clone(),
                None => match side.create_folder(folder).await {
                    Ok(()) | Err(Error::Exists) => continue,
                    Err(e) if e.is_about_connection() => return Err(e),
                    Err(e) => Arc::new(e),
                },
            };
            refused.insert(folder.clone(), error.clone());
            let path = side.path(folder);
            let mut empty = true;
            for i in items.iter_mut().filter(|i| i.to == path) {
                empty = false;
                // Trying again then begins with the folder.
                i.pack = None;
                i.folders = (1..=folder.split('/').count()).map(|n| side.path(&folder.split('/').take(n).collect::<Vec<_>>().join("/"))).collect();
                if matches!(i.state, State::Waiting) {
                    i.state = State::Failed(error.clone());
                }
            }
            if empty {
                let entry = Entry { name: name.into(), kind: Kind::Folder, link: None, size: None, modified: None, mode: None };
                let found = Found { folder: above.into(), entry, source: Source::Nothing, problem: None };
                items.push(item(&found, name.into(), false, State::Failed(error)));
            }
        }
        Ok(items)
    }

    /// If there are very many small files and the server can unpack an archive, the user decides.
    async fn suggest_archive(self: &Arc<Self>, to: &str, items: &mut [Item]) -> Result<()> {
        let small = |i: &&mut Item| matches!((&i.state, &i.source), (State::Waiting, Source::Here(_))) && i.size.is_some_and(|s| s <= pack::SMALL);
        let count = items.iter_mut().filter(small).count();
        if count < pack::WORTH {
            return Ok(());
        }
        // On its own, so that it also cleans up behind itself if the order is called off meanwhile.
        let (browser, folder) = (self.browser.clone(), to.to_string());
        let mode = self.runtime.spawn(async move { browser.unpacks(&folder).await }).await.expect("does not panic");
        // If this has not worked, there still is the usual way.
        let Ok(Some(mode)) = mode else { return Ok(()) };
        if self.ask.archive(count).await.ok_or(Error::Cancelled)? {
            let base: Arc<str> = to.into();
            items.iter_mut().filter(small).for_each(|i| i.pack = Some((base.clone(), mode)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_has_changed() {
        let entry = |size: u64, at: u64| Entry { name: "a".into(), kind: Kind::File, link: None, size: Some(size), modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(at)), mode: None };
        let hour = 3600;
        for (new, old, precise, vague) in [
            // The same. Without a precise time, it could still have been changed a moment ago.
            ((5, 100 * hour), (5, 100 * hour), None, Some(Change::Changed)),
            ((5, 100 * hour + 1), (5, 100 * hour), None, Some(Change::Changed)),
            ((5, 100 * hour + 9), (5, 100 * hour), Some(Change::Changed), Some(Change::Changed)),
            // Uploaded long after it was last changed
            ((5, 100 * hour), (5, 101 * hour), None, Some(Change::Changed)),
            ((5, 100 * hour), (5, 200 * hour), None, None),
            // Another size
            ((6, 200 * hour), (5, 100 * hour), Some(Change::Changed), Some(Change::Changed)),
            ((6, 100 * hour), (5, 101 * hour), Some(Change::Older), Some(Change::Changed)),
            ((6, 100 * hour), (5, 200 * hour), Some(Change::Older), Some(Change::Older)),
        ] {
            let (a, b) = (entry(new.0, new.1), entry(old.0, old.1));
            assert_eq!((change(&a, &b, Duration::ZERO), change(&a, &b, ZONES)), (precise, vague), "{new:?} {old:?}");
        }
        let timeless = |size: Option<u64>| Entry { size, modified: None, ..entry(0, 0) };
        assert_eq!(change(&timeless(Some(5)), &timeless(Some(5)), Duration::ZERO), None);
        assert_eq!(change(&timeless(Some(5)), &timeless(None), Duration::ZERO), Some(Change::Changed));
    }

    #[test]
    fn names_for_a_second_copy() {
        let free = |name: &str, taken: &[&str]| free_name(name, |n| taken.contains(&n));
        assert_eq!(free("photo.jpg", &[]), "photo (2).jpg");
        assert_eq!(free("photo.jpg", &["photo (2).jpg", "photo (3).jpg"]), "photo (4).jpg");
        assert_eq!(free("site.tar.gz", &[]), "site (2).tar.gz");
        assert_eq!(free(".htaccess", &[]), ".htaccess (2)");
        assert_eq!(free("README", &[]), "README (2)");
        assert_eq!(free(".tar.gz", &[]), ".tar (2).gz");
    }
}
