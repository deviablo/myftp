//! Whole selections in the background, and files that are open in an editor.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use ftp_core::*;
use tokio::runtime::Handle;

/// Answers questions from a list, and notes what was asked.
#[derive(Default)]
struct Script {
    answers: Mutex<Vec<Option<(Answer, bool)>>>,
    asked: Mutex<Vec<(String, bool)>>,
}

#[async_trait::async_trait]
impl Ask for Script {
    async fn clash(&self, clash: Clash) -> Option<(Answer, bool)> {
        assert!(clash.old.0.is_some() && clash.new.0.is_some(), "both sizes are there for comparing");
        self.asked.lock().unwrap().push((clash.name, clash.more));
        self.answers.lock().unwrap().remove(0)
    }
}

struct Setup {
    place: Place,
    browser: Arc<Browser>,
    queue: Queue,
    script: Arc<Script>,
}

async fn with_connector(place: Place, connector: Connector, answers: &[Option<(Answer, bool)>]) -> Setup {
    let connector = Arc::new(connector);
    let browser = Arc::new(Browser::new(connector));
    let script = Arc::new(Script { answers: Mutex::new(answers.to_vec()), ..Default::default() });
    let queue = Queue::with_pauses(browser.clone(), script.clone(), Handle::current(), vec![Duration::from_millis(10); 3]);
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
        tokio::time::timeout(Duration::from_secs(20), wait).await.expect("comes to an end");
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
    let s = sftp_at(place, port, &[]).await;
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
    let port = cutting_proxy(real, &[u64::MAX, u64::MAX, 1, 1, 1, 1, 1, 1, 1, 1]).await;
    let s = sftp_at(place, port, &[]).await;
    for n in ["a", "b", "c"] {
        s.write(&format!("here/{n}"), n);
    }
    s.up(&["a", "b", "c"], "/").await;
    assert_eq!(s.states(), ["a ConnectionLost", "b ConnectionLost", "c ConnectionLost"]);
    // Four are left for the next round, so the last one succeeds only with the one after it.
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
