//! Whole selections in the background, and files that are open in an editor.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use ftp_core::{Result, *};
use tokio::runtime::Handle;

/// Answers questions from a list, and notes what was asked.
#[derive(Default)]
struct Script {
    answers: Mutex<Vec<Option<(Answer, bool)>>>,
    asked: Mutex<Vec<(String, bool)>>,
    /// The answer about archives, and how often it was wanted.
    archive: Mutex<(Option<bool>, usize)>,
}

#[async_trait::async_trait]
impl Ask for Script {
    async fn clash(&self, clash: Clash) -> Option<(Answer, bool)> {
        assert!(clash.old.0.is_some() && clash.new.0.is_some(), "both sizes are there for comparing");
        self.asked.lock().unwrap().push((clash.name, clash.more));
        self.answers.lock().unwrap().remove(0)
    }

    async fn archive(&self, _: usize) -> Option<bool> {
        let mut a = self.archive.lock().unwrap();
        a.1 += 1;
        a.0
    }
}

struct Setup {
    place: Place,
    browser: Arc<Browser>,
    queue: Queue,
    script: Arc<Script>,
}

async fn with_connector(place: Place, connector: Connector, answers: &[Option<(Answer, bool)>]) -> Setup {
    with_hands(place, connector, answers, 4).await
}

async fn with_hands(place: Place, connector: Connector, answers: &[Option<(Answer, bool)>], hands: usize) -> Setup {
    let connector = Arc::new(connector);
    let browser = Arc::new(Browser::new(connector));
    let script = Arc::new(Script { answers: Mutex::new(answers.to_vec()), ..Default::default() });
    let queue = Queue::with_pauses(browser.clone(), script.clone(), Handle::current(), vec![Duration::from_millis(10); 3], hands);
    Setup { place, browser, queue, script }
}

async fn sftp(answers: &[Option<(Answer, bool)>]) -> Setup {
    let place = Place::new();
    let port = sftp::start(sftp::Options::new(place.server())).await;
    sftp_at(place, port, answers).await
}

async fn sftp_at(place: Place, port: u16, answers: &[Option<(Answer, bool)>]) -> Setup {
    let connector = Connector::new(account(Protocol::Sftp, port), place.trust.clone());
    accept(&connector, &place.trust).await;
    with_connector(place, connector, answers).await
}

/// One file after the other, for tests that count.
async fn single(place: Place, port: u16) -> Setup {
    let connector = Connector::new(account(Protocol::Sftp, port), place.trust.clone());
    accept(&connector, &place.trust).await;
    with_hands(place, connector, &[], 1).await
}

impl Setup {
    fn write(&self, path: &str, content: &str) -> PathBuf {
        let path = self.place.dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.place.dir.path().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    async fn up(&self, names: &[&str], to: &str) {
        let what = names.iter().map(|n| self.place.here(n)).collect();
        self.queue.add(Order::Up { what, to: to.into() }).await.unwrap();
        self.settled().await;
    }

    async fn down(&self, from: &str, names: &[&str]) {
        let what = self.browser.list(from).await.unwrap().into_iter().filter(|e| names.contains(&e.name.as_str())).collect();
        self.queue.add(Order::Down { from: from.into(), what, to: self.place.dir.path().join("here") }).await.unwrap();
        self.settled().await;
    }

    async fn settled(&self) {
        let mut changes = self.queue.changes();
        let wait = async {
            while self.queue.is_busy() {
                changes.changed().await.unwrap();
            }
        };
        tokio::time::timeout(Duration::from_secs(90), wait).await.expect("comes to an end");
    }

    /// Name and state of every job, sorted.
    fn states(&self) -> Vec<String> {
        let mut all: Vec<_> = self.queue.jobs().iter().map(|j| format!("{} {}", j.name, match &j.state { State::Failed(e) => format!("{e:?}"), s => format!("{s:?}") })).collect();
        all.sort();
        all
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn whole_folders_both_ways() {
    let s = sftp(&[]).await;
    s.write("here/site/index.html", "hello");
    s.write("here/site/img/deep/a.jpg", "aaa");
    std::fs::create_dir(s.place.here("site/empty")).unwrap();
    // Leads in a circle. Must neither hang nor vanish without a word.
    std::os::unix::fs::symlink("..", s.place.here("site/loop")).unwrap();
    s.write("here/one.txt", "1");
    s.up(&["site", "one.txt"], "/").await;
    assert_eq!(s.states(), ["a.jpg Done", "index.html Done", "loop Skipped", "one.txt Done"]);
    assert_eq!((s.read("server/site/index.html"), s.read("server/site/img/deep/a.jpg"), s.read("server/one.txt")), ("hello".into(), "aaa".into(), "1".into()));
    assert!(s.place.server().join("site/empty").is_dir());
    let sum = s.queue.summary();
    assert_eq!((sum.files, sum.finished, sum.done, sum.total, sum.ups, sum.failed), (3, 3, 9, 9, 3, 0));

    std::fs::remove_dir_all(s.place.here("site")).unwrap();
    s.queue.clear();
    std::os::unix::fs::symlink("..", s.place.server().join("site/loop")).unwrap();
    s.down("/", &["site"]).await;
    assert_eq!(s.states(), ["a.jpg Done", "index.html Done", "loop Skipped"]);
    assert_eq!(s.read("here/site/img/deep/a.jpg"), "aaa");
    assert!(s.place.here("site/empty").is_dir() && !s.place.here("site/loop").exists());
    assert_eq!(s.queue.summary().files, 2, "a new round begins to count from the start");
}

#[tokio::test(flavor = "multi_thread")]
async fn questions_about_existing_files() {
    let s = sftp(&[Some((Answer::KeepBoth, false)), Some((Answer::Skip, false)), Some((Answer::Replace, true))]).await;
    for n in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"] {
        s.write(&format!("here/{n}"), "new");
        if n != "e.txt" {
            s.write(&format!("server/{n}"), "older");
        }
    }
    s.write("server/a (2).txt", "also taken");
    s.up(&["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"], "/").await;
    let asked: Vec<_> = s.script.asked.lock().unwrap().clone();
    assert_eq!(asked, [("a.txt".into(), true), ("b.txt".into(), true), ("c.txt".into(), true)]);
    assert_eq!(s.states(), ["a (3).txt Done", "b.txt Skipped", "c.txt Done", "d.txt Done", "e.txt Done"]);
    assert_eq!((s.read("server/a.txt"), s.read("server/a (2).txt"), s.read("server/a (3).txt")), ("older".into(), "also taken".into(), "new".into()));
    assert_eq!((s.read("server/b.txt"), s.read("server/c.txt"), s.read("server/d.txt")), ("older".into(), "new".into(), "new".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn calling_it_off_leaves_nothing() {
    let s = sftp(&[None]).await;
    s.write("here/new/x", "x");
    s.write("here/a", "new");
    s.write("server/a", "old");
    s.up(&["new", "a"], "/").await;
    assert_eq!((s.states().len(), s.place.names(), s.read("server/a")), (0, vec!["a".to_string()], "old".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_where_a_folder_should_be() {
    let s = sftp(&[]).await;
    s.write("here/x/in", "1");
    s.write("server/x", "a file");
    s.write("here/y", "a file");
    s.write("server/y/in", "2");
    s.up(&["x", "y"], "/").await;
    assert_eq!(s.states(), ["x Exists", "y Exists"]);
    assert_eq!((s.read("server/x"), s.read("server/y/in")), ("a file".into(), "2".into()));
    assert!(s.queue.jobs().iter().all(|j| matches!(j.state, State::Failed(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn trouble_with_one_does_not_stop_the_others() {
    use std::os::unix::fs::PermissionsExt;
    let s = sftp(&[]).await;
    s.write("here/a", "1");
    s.write("here/locked", "2");
    s.write("here/z", "3");
    std::fs::set_permissions(s.place.here("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
    s.up(&["a", "locked", "z"], "/").await;
    let sum = s.queue.summary();
    assert_eq!((sum.finished, sum.failed, sum.trouble.as_ref().unwrap().0.as_str()), (3, 1, "locked"));
    assert_eq!(s.place.names(), ["a", "z"]);
    std::fs::set_permissions(s.place.here("locked"), std::fs::Permissions::from_mode(0o600)).unwrap();
    s.queue.retry_all();
    s.settled().await;
    assert_eq!(s.states(), ["a Done", "locked Done", "z Done"]);
    assert_eq!(s.queue.summary().files, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_cannot_be_created_can_be_tried_again() {
    use std::os::unix::fs::PermissionsExt;
    let s = sftp(&[]).await;
    s.write("here/a/b/file", "1");
    std::fs::create_dir(s.place.here("a/none")).unwrap();
    let lock = |mode| std::fs::set_permissions(s.place.server(), std::fs::Permissions::from_mode(mode)).unwrap();
    lock(0o500);
    s.up(&["a"], "/").await;
    assert!(s.queue.jobs().iter().all(|j| matches!(&j.state, State::Failed(e) if matches!(**e, Error::PermissionDenied))), "{:?}", s.states());
    lock(0o700);
    s.queue.retry_all();
    s.settled().await;
    assert_eq!(s.read("server/a/b/file"), "1");
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_going_on_and_clearing_away() {
    let place = Place::new();
    let options = sftp::Options::new(place.server());
    let port = sftp::start(options).await;
    let s = single(place, port).await;
    let big = content(60_000_000);
    std::fs::write(s.place.here("big"), &big).unwrap();
    s.write("here/next", "n");
    let what = vec![s.place.here("big"), s.place.here("next")];
    s.queue.add(Order::Up { what, to: "/".into() }).await.unwrap();
    while s.queue.summary().done < 1_000_000 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    s.queue.stop_all();
    s.settled().await;
    assert_eq!(s.states(), ["big Stopped", "next Stopped"]);
    assert_eq!(s.place.names().len(), 1, "the unfinished file waits under a hidden name");
    assert!(s.place.names()[0].starts_with(".big.myftp-"));

    s.queue.retry(s.queue.jobs()[0].id);
    s.settled().await;
    assert_eq!(s.states(), ["big Done", "next Stopped"]);
    assert!(std::fs::read(s.place.server().join("big")).unwrap() == big);

    std::fs::remove_file(s.place.server().join("big")).unwrap();
    s.queue.clear();
    s.queue.add(Order::Up { what: vec![s.place.here("big")], to: "/".into() }).await.unwrap();
    while s.queue.summary().done < 1_000_000 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    tokio::time::timeout(Duration::from_secs(10), s.queue.finish()).await.unwrap();
    assert_eq!((s.place.names().len(), s.queue.is_empty()), (0, true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_fails_everything_at_once() {
    let place = Place::new();
    let real = sftp::start(sftp::Options::new(place.server())).await;
    // The first two are for the key and the browser, then nothing gets through any more.
    let port = cutting_proxy(real, &[u64::MAX, u64::MAX, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]).await;
    let s = single(place, port).await;
    for n in ["a", "b", "c"] {
        s.write(&format!("here/{n}"), n);
    }
    s.up(&["a", "b", "c"], "/").await;
    assert_eq!(s.states(), ["a ConnectionLost", "b ConnectionLost", "c ConnectionLost"]);
    // Five each time. The rest is not enough for the next round, so the last one succeeds only with the one after it.
    s.queue.retry_all();
    s.settled().await;
    s.queue.retry_all();
    s.settled().await;
    assert_eq!(s.states(), ["a Done", "b Done", "c Done"]);
    assert_eq!(s.place.names(), ["a", "b", "c"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_browser_comes_back() {
    let place = Place::new();
    let real = sftp::start(sftp::Options::new(place.server())).await;
    let port = cutting_proxy(real, &[u64::MAX, 6000, 6000]).await;
    let s = sftp_at(place, port, &[]).await;
    s.write("server/a", "1");
    let mut failed = 0;
    for _ in 0..200 {
        match s.browser.list("/").await {
            Ok(l) => assert_eq!(l.len(), 1),
            Err(e) => {
                assert!(e.is_transient(), "{e:?}");
                failed += 1;
            }
        }
    }
    assert!(failed <= 2, "{failed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn editing() {
    let s = sftp(&[]).await;
    s.write("server/www/index.html", "one");
    let base = s.place.dir.path().join("edits");
    let edit = Edit::open(s.browser.clone(), &base, "/www/index.html", &Progress::default()).await.unwrap();
    assert_eq!(std::fs::read_to_string(edit.copy()).unwrap(), "one");
    assert!(edit.copy().ends_with("index.html") && !edit.is_ahead().await);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(edit.copy().parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    let quick = |d| tokio::time::timeout(Duration::from_millis(d), edit.saved());
    assert!(quick(1300).await.is_err(), "nothing was saved yet");

    // The way many editors save: a new file takes the place of the old one.
    std::fs::write(edit.copy().with_extension("tmp"), "two!").unwrap();
    std::fs::rename(edit.copy().with_extension("tmp"), edit.copy()).unwrap();
    quick(5000).await.unwrap();
    assert!(edit.is_ahead().await);
    edit.upload(false).await.unwrap();
    assert_eq!(s.read("server/www/index.html"), "two!");
    assert!(!edit.is_ahead().await);

    // Somebody else was faster
    s.write("server/www/index.html", "from somebody else");
    std::fs::write(edit.copy(), "three").unwrap();
    quick(5000).await.unwrap();
    assert!(matches!(edit.upload(false).await, Err(Error::ChangedOnServer)));
    assert_eq!(s.read("server/www/index.html"), "from somebody else");
    assert!(edit.is_ahead().await);
    assert!(quick(1300).await.is_err(), "does not ask about the same state over and over");
    edit.upload(true).await.unwrap();
    assert_eq!(s.read("server/www/index.html"), "three");
    std::fs::write(edit.copy(), "four").unwrap();
    edit.upload(false).await.unwrap();

    // Deleted on the server is changed, too
    std::fs::remove_file(s.place.server().join("www/index.html")).unwrap();
    std::fs::write(edit.copy(), "five5").unwrap();
    assert!(matches!(edit.upload(false).await, Err(Error::ChangedOnServer)));
    assert_eq!(std::fs::read_to_string(edit.copy()).unwrap(), "five5", "what was written is not lost");
    let safe = s.place.dir.path().join("safe");
    assert!(edit.finish(&safe, true).await.is_none());
    assert!(!safe.exists());
    assert_eq!(names(&base), Vec::<String>::new());
    assert!(Edit::open(s.browser.clone(), &base, "/www", &Progress::default()).await.is_err());
    assert_eq!(names(&base), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_several_counts_all() {
    let s = sftp(&[]).await;
    s.write("server/a/1", "");
    s.write("server/a/2", "");
    s.write("server/b", "");
    s.write("server/stays", "");
    let what: Vec<_> = s.browser.list("/").await.unwrap().into_iter().filter(|e| e.name != "stays").collect();
    let progress = Progress::default();
    s.browser.remove("/", &what, &progress).await.unwrap();
    assert_eq!((progress.done(), s.place.names()), (4, vec!["stays".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn over_ftp_and_to_the_pretend_server() {
    let place = Place::new();
    let port = modern_ftp::plain(place.server()).await;
    let connector = Connector::new(account(Protocol::Ftp, port), place.trust.clone());
    let s = with_connector(place, connector, &[Some((Answer::Replace, false))]).await;
    s.write("here/site/a", "new");
    s.write("server/site/a", "older");
    s.write("here/site/sub/b", "b");
    s.up(&["site"], "/").await;
    assert_eq!((s.states(), s.read("server/site/a"), s.read("server/site/sub/b")), (vec!["a Done".into(), "b Done".into()], "new".into(), "b".into()));

    let place = Place::new();
    let connector = Connector::pretend(place.server(), Protocol::Ftps);
    let s = with_connector(place, connector, &[]).await;
    assert_eq!(s.browser.connect().await.unwrap(), (Protocol::Ftps, "/".into()));
    s.write("here/site/a", "new");
    s.up(&["site"], "/").await;
    std::fs::remove_dir_all(s.place.here("site")).unwrap();
    s.queue.clear();
    s.down("/", &["site"]).await;
    assert_eq!((s.states(), s.read("here/site/a")), (vec!["a Done".into()], "new".into()));
    assert!(matches!(s.browser.list("/../..").await, Err(Error::BadName)));
}

/// How many work at the same time, at most, until everything is settled.
async fn most_at_once(s: &Setup) -> usize {
    let mut most = 0;
    while s.queue.is_busy() {
        most = most.max(s.queue.jobs().iter().filter(|j| matches!(j.state, State::Running)).count());
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    most
}

#[tokio::test(flavor = "multi_thread")]
async fn several_at_once() {
    let s = sftp(&[]).await;
    let all: Vec<_> = (0..12).map(|n| content(9_000_000 + n)).collect();
    for (n, c) in all.iter().enumerate() {
        std::fs::write(s.place.here(&n.to_string()), c).unwrap();
    }
    s.queue.add(Order::Up { what: (0..12).map(|n| s.place.here(&n.to_string())).collect(), to: "/".into() }).await.unwrap();
    let most = most_at_once(&s).await;
    assert!((2..=4).contains(&most), "{most}");
    assert!(s.states().iter().all(|j| j.ends_with("Done")), "{:?}", s.states());
    for (n, c) in all.iter().enumerate() {
        assert!(std::fs::read(s.place.server().join(n.to_string())).unwrap() == *c, "{n}");
    }
    assert_eq!(s.place.names().len(), 12);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_allows_few_connections() {
    let place = Place::new();
    let options = sftp::Options::new(place.server());
    let logins = options.logins.clone();
    let port = sftp::start(options).await;
    let s = sftp_at(place, port, &[]).await;
    for n in 0..40 {
        std::fs::write(s.place.here(&n.to_string()), content(200_000)).unwrap();
    }
    let up = || Order::Up { what: (0..40).map(|n| s.place.here(&n.to_string())).collect(), to: "/".into() };
    s.browser.connect().await.unwrap();
    logins.store(2, std::sync::atomic::Ordering::SeqCst);
    s.queue.add(up()).await.unwrap();
    let most = most_at_once(&s).await;
    assert!(most <= 2, "{most}");
    assert!(s.states().iter().all(|j| j.ends_with("Done")), "nobody notices: {:?}", s.states());
}

#[tokio::test(flavor = "multi_thread")]
async fn one_connection_breaks_and_the_others_do_the_rest() {
    let place = Place::new();
    let real = sftp::start(sftp::Options::new(place.server())).await;
    // For the key, the browser and the first one. The second breaks in the middle, and never gets back.
    let port = cutting_proxy(real, &[u64::MAX, u64::MAX, u64::MAX, 3_000_000, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]).await;
    let s = sftp_at(place, port, &[]).await;
    let c = content(20_000_000);
    for n in 0..6 {
        std::fs::write(s.place.here(&n.to_string()), &c).unwrap();
    }
    s.queue.add(Order::Up { what: (0..6).map(|n| s.place.here(&n.to_string())).collect(), to: "/".into() }).await.unwrap();
    s.settled().await;
    assert!(s.states().iter().all(|j| j.ends_with("Done")), "{:?}", s.states());
    assert_eq!(s.place.names().len(), 6);
    assert!((0..6).all(|n| std::fs::read(s.place.server().join(n.to_string())).unwrap() == c));
}

#[tokio::test(flavor = "multi_thread")]
async fn two_for_the_same_place_come_one_after_the_other() {
    let s = sftp(&[Some((Answer::Replace, true)); 1]).await;
    std::fs::write(s.place.here("a"), content(20_000_000)).unwrap();
    s.write("here/other/a", "the last one");
    s.queue.add(Order::Up { what: vec![s.place.here("a")], to: "/".into() }).await.unwrap();
    s.queue.add(Order::Up { what: vec![s.place.here("other/a")], to: "/".into() }).await.unwrap();
    s.settled().await;
    assert_eq!((s.states(), s.read("server/a")), (vec!["a Done".to_string(); 2], "the last one".into()));
    assert_eq!(s.place.names(), ["a"]);
}

// ---- Archives

type Shell = Arc<dyn Fn(String) -> String + Send + Sync>;

/// A folder with many small files, and a server that runs commands.
async fn many(shell: Option<Shell>, answers: &[Option<(Answer, bool)>], yes: Option<bool>, cuts: &[u64]) -> Setup {
    let place = Place::new();
    let mut options = sftp::Options::new(place.server());
    options.shell = shell;
    let mut port = sftp::start(options).await;
    if !cuts.is_empty() {
        port = cutting_proxy(port, cuts).await;
    }
    let s = sftp_at(place, port, answers).await;
    s.script.archive.lock().unwrap().0 = yes;
    for n in 0..700 {
        s.write(&format!("here/site/{}/it's $(file) {n}", n % 7), &format!("{n}").repeat(n));
    }
    s.write("here/site/ä \"quoted\"\\", "x");
    s
}

fn plain() -> Option<Shell> {
    Some(Arc::new(|c| c))
}

impl Setup {
    /// Everything is there, and nothing else.
    fn complete(&self) {
        let jobs = self.queue.jobs();
        assert!(jobs.len() == 701 && jobs.iter().all(|j| matches!(j.state, State::Done)), "{:?}", jobs.iter().find(|j| !matches!(j.state, State::Done)));
        for n in 0..700 {
            assert!(self.read(&format!("server/site/{}/it's $(file) {n}", n % 7)) == format!("{n}").repeat(n), "{n}");
        }
        assert_eq!(self.read("server/site/ä \"quoted\"\\"), "x");
        assert_eq!((self.place.names(), names(&self.place.server().join("site")).len()), (vec!["site".to_string()], 8), "nothing is left behind");
        let sum = self.queue.summary();
        assert_eq!((sum.files, sum.finished, sum.done), (701, 701, sum.total));
    }

    async fn clean(&self) {
        for _ in 0..3000 {
            if !self.place.names().iter().any(|n| n.starts_with('.')) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{:?}", self.place.names());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn as_an_archive() {
    let count = Arc::new(Mutex::new(0));
    let c = count.clone();
    let s = many(Some(Arc::new(move |command| { *c.lock().unwrap() += 1; command })), &[], Some(true), &[]).await;
    s.up(&["site"], "/").await;
    s.complete();
    assert_eq!(s.script.archive.lock().unwrap().1, 1);
    // One to try it out.
    assert!((2..=16).contains(&*count.lock().unwrap()), "{count:?}");
    // The same permissions as one by one.
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &str| std::fs::metadata(s.place.server().join(p)).unwrap().permissions().mode() & 0o7777;
    s.write("here/single", "1");
    s.up(&["single"], "/").await;
    assert_eq!(mode("single"), mode("site/3/it's $(file) 3"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archive_over_existing_files() {
    use std::os::unix::fs::PermissionsExt;
    let s = many(plain(), &[Some((Answer::Replace, true))], Some(true), &[]).await;
    let secret = s.write("server/site/0/it's $(file) 7", "old");
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o640)).unwrap();
    // A link stays one, and its file is replaced.
    s.write("server/site/real", "old");
    std::fs::create_dir_all(s.place.server().join("site/1")).unwrap();
    std::os::unix::fs::symlink("../real", s.place.server().join("site/1/it's $(file) 8")).unwrap();
    s.up(&["site"], "/").await;
    assert_eq!((s.read("server/site/real"), s.read("server/site/0/it's $(file) 7")), ("8".repeat(8), "7".repeat(7)));
    assert_eq!(std::fs::metadata(&secret).unwrap().permissions().mode() & 0o777, 0o640);
    assert!(std::fs::symlink_metadata(s.place.server().join("site/1/it's $(file) 8")).unwrap().is_symlink());
    std::fs::remove_file(s.place.server().join("site/real")).unwrap();
    std::fs::remove_file(s.place.server().join("site/1/it's $(file) 8")).unwrap();
    s.write("server/site/1/it's $(file) 8", &"8".repeat(8));
    s.clean().await;
    s.complete();
}

#[tokio::test(flavor = "multi_thread")]
async fn no_question_if_the_server_cannot_unpack() {
    let elsewhere = tempfile::tempdir().unwrap();
    let folder = elsewhere.path().display().to_string();
    let shells: [Option<Shell>; 5] = [
        None,
        Some(Arc::new(|_| "echo 'This account is for files only.' >&2; exit 1".into())),
        Some(Arc::new(|_| "no-such-program".into())),
        // Says it has, but nothing is to be seen.
        Some(Arc::new(|_| "cat >/dev/null".into())),
        Some(Arc::new(move |_| format!("tar -xf - -C '{folder}'"))),
    ];
    side_by_side(shells.into_iter().enumerate().map(|(n, shell)| async move {
        let s = many(shell, &[], Some(true), &[]).await;
        s.up(&["site"], "/").await;
        s.complete();
        assert_eq!(s.script.archive.lock().unwrap().1, 0, "{n}");
    })).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_thanks_and_calling_it_off() {
    let s = many(plain(), &[], Some(false), &[]).await;
    s.up(&["site"], "/").await;
    s.complete();
    let s = many(plain(), &[], None, &[]).await;
    s.up(&["site"], "/").await;
    assert_eq!((s.states().len(), s.place.names().len()), (0, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archive_that_fails_goes_the_usual_way() {
    let shells: [Shell; 3] = [
        // Works when it is tried out, and never again.
        Arc::new({ let first = Mutex::new(true); move |c| if std::mem::take(&mut *first.lock().unwrap()) { c } else { "exit 2".into() } }),
        // Ends in the middle.
        Arc::new({ let first = Mutex::new(true); move |c| if std::mem::take(&mut *first.lock().unwrap()) { c } else { format!("head -c 30000 | {c}") } }),
        // Loses a file and shortens another, and says that all is well.
        Arc::new(|c| { let folder = c.split("-C ").nth(1).unwrap().to_string(); format!("{c}; cd {folder}; rm -f 5; test -s 9 && : > 9; exit 0") }),
    ];
    side_by_side(shells.into_iter().map(|shell| async move {
        let s = many(Some(shell), &[], Some(true), &[]).await;
        s.up(&["site"], "/").await;
        s.clean().await;
        s.complete();
    })).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archive_over_a_bad_line() {
    // Wherever it breaks: while sending, unpacking or moving.
    side_by_side((1..=20).map(|n| async move {
        let cut = n * 25_000;
        let s = many(plain(), &[], Some(true), &[u64::MAX, u64::MAX, cut, cut, cut + 11_000, u64::MAX]).await;
        s.up(&["site"], "/").await;
        s.clean().await;
        s.complete();
    })).await;
}

async fn side_by_side(all: impl Iterator<Item = impl std::future::Future<Output = ()> + Send + 'static>) {
    for one in all.map(tokio::spawn).collect::<Vec<_>>() {
        one.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_an_archive() {
    // Takes its time, so that there is something to stop.
    let slow = { let first = Mutex::new(true); move |c: String| if std::mem::take(&mut *first.lock().unwrap()) { c } else { format!("sleep 0.5; {c}") } };
    let s = many(Some(Arc::new(slow)), &[], Some(true), &[]).await;
    s.queue.add(Order::Up { what: vec![s.place.here("site")], to: "/".into() }).await.unwrap();
    while !s.queue.jobs().iter().any(|j| matches!(j.state, State::Running)) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Only one of them.
    let one = s.queue.jobs().iter().find(|j| matches!(j.state, State::Running)).unwrap().id;
    s.queue.stop(one);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(s.queue.is_busy());
    s.queue.stop_all();
    s.settled().await;
    let done = s.queue.jobs().iter().filter(|j| matches!(j.state, State::Done)).count();
    assert!(done < 701 && s.queue.jobs().iter().all(|j| matches!(j.state, State::Done | State::Stopped)));
    s.clean().await;
    s.queue.retry_all();
    s.settled().await;
    s.clean().await;
    assert!(s.queue.jobs().iter().all(|j| matches!(j.state, State::Done)), "{:?}", s.states());
    assert_eq!(names(&s.place.server().join("site/3")).len(), 100);
    tokio::time::timeout(Duration::from_secs(10), s.queue.finish()).await.unwrap();
}

// ---- Deleting

fn heap(s: &Setup) -> usize {
    let mut all = 0;
    for a in 0..12 {
        for b in 0..5 {
            for n in 0..9 {
                s.write(&format!("server/heap/{a}/{b}/{n}"), "x");
                all += 1;
            }
            all += 1;
        }
        all += 1;
    }
    for n in 0..300 {
        s.write(&format!("server/heap/f{n}"), "x");
    }
    s.write("server/stays/file", "precious");
    std::os::unix::fs::symlink("../../stays", s.place.server().join("heap/3/link")).unwrap();
    std::fs::create_dir(s.place.server().join("heap/empty")).unwrap();
    all + 300 + 1 + 1 + 1
}

async fn delete(s: &Setup, name: &str, progress: &Progress) -> Result<()> {
    let what: Vec<_> = s.browser.list("/").await.unwrap().into_iter().filter(|e| e.name == name).collect();
    assert_eq!(what.len(), 1);
    tokio::time::timeout(Duration::from_secs(60), s.browser.remove("/", &what, progress)).await.expect("comes to an end")
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_lot() {
    let place = Place::new();
    let port = modern_ftp::plain(place.server()).await;
    let connector = Connector::new(account(Protocol::Ftp, port), place.trust.clone());
    for s in [sftp(&[]).await, with_connector(place, connector, &[]).await] {
        let all = heap(&s);
        let progress = Progress::default();
        delete(&s, "heap", &progress).await.unwrap();
        assert_eq!((progress.done() as usize, s.place.names(), s.read("server/stays/file")), (all, vec!["stays".to_string()], "precious".into()));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_with_trouble() {
    use std::os::unix::fs::PermissionsExt;
    // Something in the middle cannot be deleted.
    let s = sftp(&[]).await;
    heap(&s);
    let locked = s.place.server().join("heap/7/2");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    assert!(matches!(delete(&s, "heap", &Progress::default()).await, Err(Error::PermissionDenied)));
    assert!(locked.join("8").exists() && s.place.server().join("stays/file").exists());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    delete(&s, "heap", &Progress::default()).await.unwrap();

    // Called off
    heap(&s);
    let progress = Progress::default();
    let stop = async {
        while progress.done() < 20 {
            tokio::time::sleep(Duration::from_micros(200)).await;
        }
        progress.cancel();
    };
    let (result, ()) = tokio::join!(delete(&s, "heap", &progress), stop);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(s.place.server().join("heap").exists());

    // Only one connection is allowed.
    let place = Place::new();
    let options = sftp::Options::new(place.server());
    let logins = options.logins.clone();
    let port = sftp::start(options).await;
    let s = sftp_at(place, port, &[]).await;
    heap(&s);
    s.browser.connect().await.unwrap();
    logins.store(0, std::sync::atomic::Ordering::SeqCst);
    delete(&s, "heap", &Progress::default()).await.unwrap();
    assert_eq!(s.place.names(), ["stays"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_while_helpers_get_lost() {
    side_by_side([8_000, 12_000, 20_000, 30_000, 45_000].into_iter().map(|cut| async move {
        let place = Place::new();
        let real = sftp::start(sftp::Options::new(place.server())).await;
        // The first two are for the key and the browser, the third is the one that deletes. All of them get lost.
        let port = cutting_proxy(real, &[u64::MAX, u64::MAX, cut, cut + 3000, cut / 2]).await;
        let s = sftp_at(place, port, &[]).await;
        heap(&s);
        delete(&s, "heap", &Progress::default()).await.unwrap();
        assert_eq!((s.place.names(), s.read("server/stays/file")), (vec!["stays".to_string()], "precious".into()));
    })).await;
}

/// Somebody who deletes a lot wants to go on working meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn looking_around_while_deleting() {
    let s = sftp(&[]).await;
    heap(&s);
    let (progress, over) = (Progress::default(), std::sync::atomic::AtomicBool::new(false));
    let look = async {
        while progress.done() == 0 {
            tokio::time::sleep(Duration::from_micros(200)).await;
        }
        assert_eq!(s.browser.list("/stays").await.unwrap().len(), 1);
        assert!(!over.load(std::sync::atomic::Ordering::SeqCst), "it had to wait");
    };
    let work = async {
        delete(&s, "heap", &progress).await.unwrap();
        over.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    tokio::join!(work, look);
    assert_eq!(s.place.names(), ["stays"]);
}

// ---- Comparing

fn all_of(folder: PathBuf) -> Vec<PathBuf> {
    std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()).collect()
}

async fn differences(s: &Setup, order: Order) -> (Comparison, Vec<String>) {
    let c = s.queue.compare(order, &Progress::default()).await.unwrap();
    let lines = c.differences.iter().map(|d| format!("{} {:?}", d.path, d.change)).collect();
    (c, lines)
}

fn change_time(path: &std::path::Path, seconds: i64) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    let at = f.metadata().unwrap().modified().unwrap();
    f.set_modified(if seconds < 0 { at - Duration::from_secs(seconds.unsigned_abs()) } else { at + Duration::from_secs(seconds as u64) }).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn comparing_two_folders() {
    let s = sftp(&[]).await;
    for f in ["index.html", "same.txt", "img/a.jpg", "img/deep/b.jpg", "older.txt", "touched.txt"] {
        s.write(&format!("here/site/{f}"), "1234");
        change_time(&s.place.here(&format!("site/{f}")), -5000);
    }
    let up = || Order::Up { what: all_of(s.place.here("site")), to: "/site".into() };
    let down = || async { Order::Down { from: "/site".into(), what: s.browser.list("/site").await.unwrap(), to: s.place.here("site") } };
    std::fs::create_dir(s.place.server().join("site")).unwrap();

    // Nothing is there yet. Looking alone changes nothing.
    let (c, found) = differences(&s, up()).await;
    assert_eq!(found, ["img/a.jpg New", "img/deep/b.jpg New", "index.html New", "older.txt New", "same.txt New", "touched.txt New"]);
    assert!(names(&s.place.server().join("site")).is_empty() && s.queue.is_empty());
    s.queue.add(c.pick(|_| true)).await.unwrap();
    s.settled().await;
    // The times went along, so both sides are the same, whatever direction it is looked at from.
    assert!(differences(&s, up()).await.1.is_empty());
    assert!(differences(&s, down().await).await.1.is_empty());

    s.write("here/site/index.html", "changed");
    s.write("here/site/new/c.txt", "c");
    change_time(&s.place.here("site/touched.txt"), 100);
    s.write("server/site/older.txt", "newer on the server");
    s.write("server/site/only-there.txt", "stays");
    let (c, found) = differences(&s, up()).await;
    assert_eq!(found, ["index.html Changed", "new/c.txt New", "older.txt Older", "touched.txt Changed"]);
    // Without a question: that was the point of looking.
    s.queue.clear();
    s.queue.add(c.pick(|d| d.change != Change::Older && d.path != "new/c.txt")).await.unwrap();
    s.settled().await;
    assert_eq!(s.states(), ["index.html Done", "touched.txt Done"]);
    assert_eq!((s.read("server/site/index.html"), s.read("server/site/older.txt"), s.read("server/site/only-there.txt")), ("changed".into(), "newer on the server".into(), "stays".into()));
    assert!(!s.place.server().join("site/new").exists(), "nobody wanted what is in it");
    assert!(s.script.asked.lock().unwrap().is_empty());

    // And the other way round
    let (c, found) = differences(&s, down().await).await;
    assert_eq!(found, ["older.txt Changed", "only-there.txt New"]);
    s.queue.add(c.pick(|_| true)).await.unwrap();
    s.settled().await;
    assert_eq!(s.read("here/site/older.txt"), "newer on the server");
    assert_eq!(differences(&s, up()).await.1, ["new/c.txt New"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn comparing_over_ftp() {
    let place = Place::new();
    let port = modern_ftp::plain(place.server()).await;
    let connector = Connector::new(account(Protocol::Ftp, port), place.trust.clone());
    let s = with_connector(place, connector, &[]).await;
    for f in ["a.txt", "sub/b.txt"] {
        s.write(&format!("here/site/{f}"), "1234");
        change_time(&s.place.here(&format!("site/{f}")), -5000);
    }
    let up = || Order::Up { what: all_of(s.place.here("site")), to: "/".into() };
    let (c, found) = differences(&s, up()).await;
    assert_eq!(found, ["a.txt New", "sub/b.txt New"]);
    s.queue.add(c.pick(|_| true)).await.unwrap();
    s.settled().await;
    // This server cannot set times, but an upload is later than the file.
    assert!(differences(&s, up()).await.1.is_empty());
    change_time(&s.place.here("site/a.txt"), 6000);
    assert_eq!(differences(&s, up()).await.1, ["a.txt Changed"]);
}

// ---- Moving

#[tokio::test(flavor = "multi_thread")]
async fn moving_into_another_folder() {
    let place = Place::new();
    let port = modern_ftp::plain(place.server()).await;
    let connector = Connector::new(account(Protocol::Ftp, port), place.trust.clone());
    for s in [sftp(&[]).await, with_connector(place, connector, &[]).await] {
        for (f, content) in [("a.txt", "a"), ("b.txt", "b"), ("folder/c.txt", "c"), ("to/b.txt", "precious")] {
            s.write(&format!("server/{f}"), content);
            s.write(&format!("here/{f}"), content);
        }
        let what = ["a.txt", "b.txt", "folder"].map(String::from);
        let stays = s.browser.move_into("/", &what, "/to").await.unwrap();
        assert_eq!(stays, ["b.txt"]);
        assert_eq!(local::move_into(&s.place.dir.path().join("here"), &what, &s.place.here("to")).unwrap(), ["b.txt"]);
        for side in ["server", "here"] {
            assert_eq!((s.read(&format!("{side}/to/b.txt")), s.read(&format!("{side}/b.txt")), s.read(&format!("{side}/to/folder/c.txt")), s.read(&format!("{side}/to/a.txt"))), ("precious".into(), "b".into(), "c".into(), "a".into()));
            assert!(!s.place.dir.path().join(side).join("a.txt").exists());
        }
        assert!(matches!(s.browser.move_into("/", &["..".to_string()], "/to").await, Err(Error::BadName)));
    }
}

/// Whoever takes over finds folders that are gone already.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_goes_on_after_the_first_connection_broke() {
    side_by_side([6_000, 9_000, 12_000, 16_000, 20_000, 26_000].into_iter().map(|cut| async move {
        let place = Place::new();
        let real = sftp::start(sftp::Options::new(place.server())).await;
        let port = cutting_proxy(real, &[u64::MAX, u64::MAX, cut]).await;
        let s = sftp_at(place, port, &[]).await;
        for n in 0..90 {
            s.write(&format!("server/{}/{n}", ["a", "b", "c"][n % 3]), "x");
        }
        let what = s.browser.list("/").await.unwrap();
        tokio::time::timeout(Duration::from_secs(60), s.browser.remove("/", &what, &Progress::default())).await.expect("ends").unwrap_or_else(|e| panic!("cut {cut}: {e:?}"));
        assert!(s.place.names().is_empty(), "cut {cut}");
    })).await;
}
