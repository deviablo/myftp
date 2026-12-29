//! Transfers whole selections in the background, one file after the other.
//!
//! An [`Order`] is first prepared: folders are searched, files that already exist lead to a question, missing folders
//! are created. Only then its files become [`Job`]s. Preparing uses the connection of the [`Browser`], so questions
//! come at once, even while something big is being transferred.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use tokio::runtime::Handle;
use tokio::sync::{watch, Notify};

use crate::path::{is_safe_name, join};
use crate::{local, Browser, Connector, Download, Entry, Error, Kind, Line, Progress, Result, Upload};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}

#[derive(Clone)]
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

    fn can_retry(&self) -> bool {
        matches!(self.state, State::Stopped | State::Failed(_)) && !matches!(self.source, Source::Nothing)
    }
}

#[derive(Default)]
struct Data {
    items: Vec<Item>,
    batch: u64,
    /// The orders that are being prepared.
    preparing: Vec<(u64, Progress)>,
    /// Unfinished files that nobody wants any more.
    rubbish: VecDeque<Work>,
    sweeping: bool,
    worker: bool,
    lost: Option<Arc<AtomicBool>>,
}

struct Inner {
    connector: Arc<Connector>,
    browser: Arc<Browser>,
    ask: Arc<dyn Ask>,
    runtime: Handle,
    pauses: Option<Vec<Duration>>,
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
        Queue::make(browser, ask, runtime, None)
    }

    /// How often and how fast to reconnect. For tests, which have no time.
    #[doc(hidden)]
    pub fn with_pauses(browser: Arc<Browser>, ask: Arc<dyn Ask>, runtime: Handle, pauses: Vec<Duration>) -> Queue {
        Queue::make(browser, ask, runtime, Some(pauses))
    }

    fn make(browser: Arc<Browser>, ask: Arc<dyn Ask>, runtime: Handle, pauses: Option<Vec<Duration>>) -> Queue {
        Queue(Arc::new(Inner { connector: browser.connector().clone(), browser, ask, runtime, pauses, data: Mutex::default(), wake: Notify::new(), changed: watch::Sender::new(0) }))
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
                d.batch = id;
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
        let mut s = Summary { preparing: data.preparing.len(), lost: data.lost.as_ref().is_some_and(|l| l.load(Ordering::Relaxed)), ..Default::default() };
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
            for i in d.items.iter_mut().filter(|i| i.can_retry() && which(i)) {
                (i.state, i.progress, i.batch) = (State::Waiting, Progress::default(), batch);
                d.batch = batch;
            }
        });
        self.0.start();
    }

    /// Takes everything off the list that is not waiting or running. Unfinished files are deleted.
    pub fn clear(&self) {
        self.0.change(|d| {
            let (stay, go): (Vec<_>, Vec<_>) = std::mem::take(&mut d.items).into_iter().partition(|i| i.state.is_active());
            d.items = stay;
            d.rubbish.extend(go.into_iter().filter_map(|i| i.work).filter(Work::has_leftovers));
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
        self.rubbish.is_empty() && !self.sweeping
    }
}

// ---- Transferring

enum Next {
    File { id: u64, work: Work, progress: Progress, folders: Vec<String> },
    Rubbish(Work),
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
        if !data.worker && (!data.rubbish.is_empty() || data.items.iter().any(|i| i.state.is_active())) {
            data.worker = true;
            self.runtime.spawn(self.clone().work());
        }
        self.wake.notify_one();
    }

    fn next(&self) -> Next {
        self.change(|d| {
            d.sweeping = false;
            if let Some(i) = d.items.iter_mut().find(|i| matches!(i.state, State::Waiting)) {
                if let Some(work) = i.work() {
                    i.state = State::Running;
                    return Next::File { id: i.id, work, progress: i.progress.clone(), folders: i.folders.clone() };
                }
            }
            match d.rubbish.pop_front() {
                Some(work) => {
                    d.sweeping = true;
                    Next::Rubbish(work)
                }
                None => Next::Nothing,
            }
        })
    }

    async fn work(self: Arc<Self>) {
        let mut line = Line::new(self.connector.clone());
        if let Some(pauses) = &self.pauses {
            line = line.with_pauses(pauses.clone());
        }
        self.data().lost = Some(line.lost());
        loop {
            match self.next() {
                Next::File { id, mut work, progress, folders } => {
                    let result = self.transfer(&mut line, id, &mut work, &progress, &folders).await;
                    self.settle(id, work, result);
                }
                Next::Rubbish(mut work) => {
                    // If it does not work, a hidden file stays behind. That is no reason to bother anybody.
                    let _ = work.discard(&mut line).await;
                }
                Next::Nothing => {
                    if tokio::time::timeout(LINGER, self.wake.notified()).await.is_err() {
                        let mut data = self.data();
                        if data.rubbish.is_empty() && !data.items.iter().any(|i| i.state.is_active()) {
                            data.worker = false;
                            break;
                        }
                    }
                }
            }
        }
        line.close().await;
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

    fn settle(&self, id: u64, work: Work, result: Result<()>) {
        self.change(|d| {
            let Some(at) = d.items.iter().position(|i| i.id == id) else { return };
            let item = &mut d.items[at];
            item.state = match result {
                Ok(()) if matches!(item.state, State::Skipped) => State::Skipped,
                Ok(()) => {
                    // The size may only have become known now.
                    item.size = Some(item.progress.done());
                    State::Done
                }
                Err(Error::Cancelled) => State::Stopped,
                Err(e) => State::Failed(Arc::new(e)),
            };
            if !matches!(item.state, State::Done | State::Skipped) {
                item.work = Some(work);
            }
            // Without a connection, the others would only fail one after the other.
            if let State::Failed(e) = item.state.clone() {
                if e.is_about_connection() {
                    d.items.iter_mut().filter(|i| matches!(i.state, State::Waiting)).for_each(|i| i.state = State::Failed(e.clone()));
                }
            }
        });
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
struct Found {
    folder: String,
    entry: Entry,
    source: Source,
    /// Why it cannot be transferred.
    problem: Option<Error>,
}

#[derive(Default)]
struct Search {
    /// Relative to the target, every folder after the one it is in.
    folders: Vec<String>,
    files: Vec<Found>,
}

impl Search {
    /// Notes one entry. Returns the folder to go on in, if it is one.
    fn note(&mut self, folder: &str, entry: Entry, source: Source, top: bool) -> Option<String> {
        if !is_safe_name(&entry.name) {
            self.files.push(Found { folder: folder.into(), entry, source: Source::Nothing, problem: Some(Error::BadName) });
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
const DEEP: usize = 60;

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
        for entry in local::list(&path)? {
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
        for entry in browser.list(&path).await? {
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
    async fn prepare(&self, order: Order, progress: &Progress) -> Result<Vec<Item>> {
        tokio::select! {
            _ = progress.cancelled() => Err(Error::Cancelled),
            r = self.plan(order, progress) => r,
        }
    }

    async fn plan(&self, order: Order, progress: &Progress) -> Result<Vec<Item>> {
        let (direction, to, search) = match order {
            Order::Up { what, to } => {
                let p = progress.clone();
                (Direction::Up, to, blocking(move || search_here(what, &p)).await?)
            }
            Order::Down { from, what, to } => {
                let to = to.to_str().ok_or(Error::BadName)?.to_string();
                (Direction::Down, to, search_there(&self.browser, from, what, progress).await?)
            }
        };
        let side = Side::of(direction, &to, &self.browser);

        // What is already there, as far as it matters.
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
                    there.insert(folder.clone(), names(inside));
                }
                Some(_) => {
                    // A file is in the place of the folder.
                    blocked.insert(folder.clone());
                }
                None => missing.push(folder.clone()),
            }
        }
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
        };
        let old = |found: &Found| {
            let on_the_way = coming.get(&(side.path(&found.folder), found.entry.name.clone())).map(|size| (Kind::File, *size, None));
            on_the_way.or_else(|| there.get(&found.folder).and_then(|t| t.get(&found.entry.name)).map(|e| (e.kind, e.size, e.modified)))
        };
        let mut clashes = search.files.iter().filter(|f| f.problem.is_none() && !matches!(f.source, Source::Nothing) && !blocked.contains(&f.folder) && matches!(old(f), Some((Kind::File, ..)))).count();
        let mut for_all = None;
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
                items.push(item(&found, name, false, State::Failed(Arc::new(problem))));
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
