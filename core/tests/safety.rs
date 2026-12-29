//! Servers that lie, and people who are up to something. Every test here was a hole once.

mod common;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, FileExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use ftp_core::{Answer, Ask, Browser, Clash, Connector, Download, Edit, Entry, Error, Kind, Line, Order, Progress, Protocol, Queue, Trust, Upload};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const BIG: usize = 5_000_003;

async fn ssh(place: &Place, options: sftp::Options) -> Arc<Connector> {
    let connector = Connector::new(account(Protocol::Sftp, sftp::start(options).await), place.trust.clone());
    accept(&connector, &place.trust).await;
    Arc::new(connector)
}

async fn ftp(place: &Place, options: old_ftp::Options) -> Arc<Connector> {
    Arc::new(Connector::new(account(Protocol::Ftp, old_ftp::start(options).await), place.trust.clone()))
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A line that gives up at once.
fn impatient(connector: &Arc<Connector>) -> Line {
    Line::new(connector.clone()).with_pauses(Vec::new())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_listing_full_of_dots_does_not_end_the_program() {
    let place = Place::new();
    std::fs::write(place.server().join("a"), "").unwrap();
    let connector = ssh(&place, sftp::Options { dots: 300_000, ..sftp::Options::new(place.server()) }).await;
    assert_eq!(Browser::new(connector).list("/").await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_spellings_that_look_the_same_stay_apart() {
    let place = Place::new();
    let here = |name: &[u8]| place.server().join(OsStr::from_bytes(name));
    for sort in ["sftp", "ftp"] {
        std::fs::create_dir_all(here(b"precious")).unwrap();
        std::fs::write(here(b"precious/x"), "").unwrap();
        let _ = std::fs::remove_file(here("dü".as_bytes()));
        symlink("precious", here("dü".as_bytes())).unwrap();
        std::fs::create_dir(here(b"d\xFC")).unwrap();
        let connector = if sort == "sftp" { ssh(&place, sftp::Options::new(place.server())).await } else { ftp(&place, old_ftp::Options::new(place.server())).await };
        let browser = Browser::new(connector);
        let real: Vec<Entry> = browser.list("/").await.unwrap().into_iter().filter(|e| e.name.starts_with('d') && e.link.is_none()).collect();
        assert_eq!(real.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["d%FC"], "{sort}");
        browser.remove("/", &real, &Progress::default()).await.unwrap();
        assert!(here(b"precious/x").exists() && !here(b"d\xFC").exists() && here("dü".as_bytes()).is_symlink(), "{sort}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_became_a_link_is_not_emptied() {
    let place = Place::new();
    for sort in ["sftp", "ftp"] {
        std::fs::create_dir_all(place.server().join("precious")).unwrap();
        std::fs::write(place.server().join("precious/x"), "").unwrap();
        std::fs::create_dir(place.server().join("a")).unwrap();
        let connector = if sort == "sftp" { ssh(&place, sftp::Options::new(place.server())).await } else { ftp(&place, old_ftp::Options::new(place.server())).await };
        let browser = Browser::new(connector);
        let a: Vec<Entry> = browser.list("/").await.unwrap().into_iter().filter(|e| e.name == "a").collect();
        std::fs::remove_dir(place.server().join("a")).unwrap();
        symlink("precious", place.server().join("a")).unwrap();
        browser.remove("/", &a, &Progress::default()).await.unwrap();
        assert!(place.server().join("precious/x").exists() && !place.server().join("a").is_symlink(), "{sort}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_cannot_be_deleted_keeps_what_is_behind_it() {
    let place = Place::new();
    let at = |name: &str| place.server().join(name);
    std::fs::create_dir(at("closed")).unwrap();
    std::fs::create_dir(at("site")).unwrap();
    std::fs::write(at("site/index"), "").unwrap();
    symlink("../site", at("closed/www")).unwrap();
    std::fs::set_permissions(at("closed"), std::fs::Permissions::from_mode(0o555)).unwrap();
    let browser = Browser::new(ftp(&place, old_ftp::Options { follow: true, ..old_ftp::Options::new(place.server()) }).await);
    let all = browser.list("/closed").await.unwrap();
    assert_eq!(all[0].kind, Kind::Folder, "this server says so");
    let result = browser.remove("/closed", &all, &Progress::default()).await;
    std::fs::set_permissions(at("closed"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_err());
    assert!(at("site/index").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_piece_leaves_no_hole() {
    let place = Place::new();
    let big = content(BIG);
    std::fs::write(place.here("big"), &big).unwrap();
    std::fs::write(place.server().join("big"), "old").unwrap();
    let connector = ssh(&place, sftp::Options { fail_write: Arc::new(AtomicU64::new(60)), ..sftp::Options::new(place.server()) }).await;
    let mut line = line(&connector);
    let mut upload = Upload::new(place.here("big"), "/big", true);
    assert!(matches!(upload.run(&mut line, &Progress::default()).await, Err(Error::Server(_))));
    assert!(upload.has_leftovers());
    assert_eq!(std::fs::read(place.server().join("big")).unwrap(), b"old");
    upload.run(&mut line, &Progress::default()).await.unwrap();
    assert!(std::fs::read(place.server().join("big")).unwrap() == big);
    assert_eq!(place.names(), ["big"]);
}

/// Passes everything on, but answers take their time.
async fn slow_proxy(to: u16) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((near, _)) = listener.accept().await {
            let ((mut nr, mut nw), (mut fr, mut fw)) = (near.into_split(), TcpStream::connect(("127.0.0.1", to)).await.unwrap().into_split());
            tokio::spawn(async move { tokio::io::copy(&mut nr, &mut fw).await });
            tokio::spawn(async move {
                let mut buffer = vec![0; 4096];
                while let Ok(n @ 1..) = fr.read(&mut buffer).await {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    if nw.write_all(&buffer[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

struct No;

#[async_trait::async_trait]
impl Ask for No {
    async fn clash(&self, _: Clash) -> Option<(Answer, bool)> {
        None
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_does_not_mix_up_the_answers() {
    for wait in (20..400).step_by(20) {
        let place = Place::new();
        std::fs::create_dir(place.server().join("dir")).unwrap();
        std::fs::write(place.server().join("a"), "a").unwrap();
        let port = slow_proxy(old_ftp::start(old_ftp::Options::new(place.server())).await).await;
        let browser = Arc::new(Browser::new(Arc::new(Connector::new(account(Protocol::Ftp, port), place.trust.clone()))));
        let what: Vec<Entry> = browser.list("/").await.unwrap().into_iter().filter(|e| e.name == "dir").collect();
        let queue = Queue::new(browser.clone(), Arc::new(No), tokio::runtime::Handle::current());
        let order = Order::Down { from: "/".into(), what, to: place.dir.path().join("here") };
        let adding = tokio::spawn({
            let queue = queue.clone();
            async move { queue.add(order).await }
        });
        tokio::time::sleep(Duration::from_millis(wait)).await;
        queue.stop_all();
        adding.await.unwrap().unwrap();
        let none = Entry { name: "nothing".into(), kind: Kind::File, link: None, size: None, modified: None, mode: None };
        assert!(browser.remove("/", &[none], &Progress::default()).await.is_err(), "after {wait} ms");
        assert_eq!(browser.list("/").await.unwrap().len(), 2, "after {wait} ms");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn names_that_begin_with_a_space_or_contain_an_arrow() {
    let place = Place::new();
    std::fs::write(place.server().join("a"), "precious").unwrap();
    std::fs::write(place.server().join(" a"), "12").unwrap();
    symlink("nowhere", place.server().join("a -> z")).unwrap();
    let browser = Browser::new(ftp(&place, old_ftp::Options::new(place.server())).await);
    let all = browser.list("/").await.unwrap();
    let mut seen: Vec<_> = all.iter().map(|e| e.name.as_str()).collect();
    seen.sort();
    assert_eq!(seen, [" a", "a", "a -> z -> nowhere"]);
    let spaced: Vec<Entry> = all.into_iter().filter(|e| e.name == " a").collect();
    browser.remove("/", &spaced, &Progress::default()).await.unwrap();
    assert_eq!(place.names(), ["a", "a -> z"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_versions_never_end_up_in_one_file() {
    let place = Place::new();
    let one = content(BIG);
    // Without exact times a change in between cannot be seen, so it has to start over.
    let options = old_ftp::Options { exact: false, ..old_ftp::Options::new(place.server()) };
    options.cuts.lock().unwrap().push_back(2_000_000);
    std::fs::write(place.server().join("f"), &one).unwrap();
    let mut line = impatient(&ftp(&place, options).await);
    let mut download = Download::new("/f", place.here("f"), false);
    assert!(download.run(&mut line, &Progress::default()).await.is_err());
    std::fs::write(place.server().join("f"), vec![7; BIG]).unwrap();
    download.run(&mut line, &Progress::default()).await.unwrap();
    assert!(std::fs::read(place.here("f")).unwrap() == vec![7; BIG]);

    // Changed while it is being read
    let (path, length) = (place.server().join("g"), 60_000_000);
    std::fs::write(&path, content(length)).unwrap();
    std::fs::File::open(&path).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    let mut line = common::line(&ssh(&place, sftp::Options::new(place.server())).await);
    let progress = Progress::default();
    let mut download = Download::new("/g", place.here("g"), false);
    let change = async {
        while progress.done() < 5_000_000 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().write_all_at(&vec![7; length], 0).unwrap();
    };
    let (result, _) = tokio::join!(download.run(&mut line, &progress), change);
    assert!(matches!(result, Err(Error::SourceChanged)), "{result:?}");
    assert!(!place.here("g").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn unfinished_copies_of_private_files_are_private() {
    let place = Place::new();
    std::fs::write(place.server().join("f"), content(BIG)).unwrap();
    std::fs::write(place.here("f"), content(BIG)).unwrap();
    for file in [place.server().join("f"), place.here("f")] {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let options = old_ftp::Options::new(place.server());
    options.cuts.lock().unwrap().extend([2_000_000, 2_000_000]);
    let mut line = impatient(&ftp(&place, options).await);
    assert!(Download::new("/f", place.here("f"), true).run(&mut line, &Progress::default()).await.is_err());
    let here = place.dir.path().join("here");
    assert_eq!(names(&here).len(), 2);
    assert!(names(&here).iter().all(|n| mode(&here.join(n)) == 0o600));

    // On the server, where changing permissions works
    let port = sftp::start(sftp::Options::new(place.server())).await;
    let connector = Arc::new(Connector::new(account(Protocol::Sftp, cutting_proxy(port, &[u64::MAX, 2_000_000]).await), place.trust.clone()));
    accept(&connector, &place.trust).await;
    assert!(Upload::new(place.here("f"), "/f", true).run(&mut impatient(&connector), &Progress::default()).await.is_err());
    assert_eq!(place.names().len(), 2);
    assert!(place.names().iter().all(|n| mode(&place.server().join(n)) == 0o600));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_cannot_fill_the_disk() {
    let place = Place::new();
    std::fs::write(place.server().join("f"), "0123456789").unwrap();
    let mut line = line(&ftp(&place, old_ftp::Options { endless: true, ..old_ftp::Options::new(place.server()) }).await);
    let mut download = Download::new("/f", place.here("f"), false);
    assert!(matches!(download.run(&mut line, &Progress::default()).await, Err(Error::SourceChanged)));
    let here = place.dir.path().join("here");
    assert!(names(&here).iter().all(|n| here.join(n).metadata().unwrap().len() <= 10));
    assert!(download.has_leftovers());
    download.discard().await.unwrap();
    assert!(names(&here).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn doubts_about_a_known_server_are_not_a_first_contact() {
    let place = Place::new();
    let options = sftp::Options::new(place.server());
    let own = options.keys[0].public_key().to_openssh().unwrap();
    let port = sftp::start(options).await;
    let other = sftp::new_key(russh::keys::Algorithm::Ed25519).public_key().to_openssh().unwrap();
    let known = place.dir.path().join("known_hosts");
    let try_with = |text: String| {
        std::fs::write(&known, text).unwrap();
        let trust = Trust::new(place.dir.path().join("none")).with_ssh_file(&known);
        async move { Connector::new(account(Protocol::Sftp, port), Arc::new(trust)).connect().await.map(drop) }
    };
    let host = format!("[127.0.0.1]:{port}");
    assert!(matches!(try_with(format!("{host} {other}\n{host} ssh-dss AAAAB3NzaC1kc3MAAAAA\n")).await, Err(Error::KeyChanged { .. })));
    assert!(matches!(try_with(format!("@revoked {host} {own}\n")).await, Err(Error::KeyChanged { .. })));
    assert!(matches!(try_with(format!("{host} {own}\n@revoked {host} {own}\n")).await, Err(Error::KeyChanged { .. })));
    assert!(matches!(try_with(format!("# {host} {own}\n@cert-authority {host} {own}\n")).await, Err(Error::UnknownKey { .. })));
    try_with(format!("other,{host} {own} comment\n{host} ssh-dss AAAAB3NzaC1kc3MAAAAA\n")).await.unwrap();

    // Our own file, damaged
    for bad in [format!("127.0.0.1 {port}x key {other}\n"), format!("127.0.0.1 {port} key garbage\n")] {
        let file = place.dir.path().join("trusted");
        std::fs::write(&file, &bad).unwrap();
        let trust = Arc::new(Trust::new(&file));
        assert!(matches!(Connector::new(account(Protocol::Sftp, port), trust.clone()).connect().await.map(drop), Err(Error::Local(_))));
        let _ = trust.accept_key("127.0.0.1", port, &own);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn blocking_a_known_server_does_not_lead_elsewhere() {
    let place = Place::new();
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
    let (port, _) = modern_ftp::encrypted(place.server(), place.dir.path(), modern_ftp::Certificate { names: vec!["evil"], expired: false }).await;
    let connect = || async {
        let account = ftp_core::Account { port: None, ..account(Protocol::Auto, 1) };
        Connector::new(account, place.trust.clone()).with_ports(closed, port).connect().await.map(drop)
    };
    assert!(matches!(connect().await, Err(Error::UntrustedCertificate { .. })));
    place.trust.accept_key("127.0.0.1", closed, &sftp::new_key(russh::keys::Algorithm::Ed25519).public_key().to_openssh().unwrap()).unwrap();
    assert!(matches!(connect().await, Err(Error::Unreachable)));
}

#[tokio::test(flavor = "multi_thread")]
async fn work_on_an_open_file_is_never_deleted_unasked() {
    let place = Place::new();
    let at = |name: &str| place.dir.path().join(name);
    let (base, safe) = (at("edits"), at("safe"));
    std::fs::write(place.server().join("f.txt"), "one").unwrap();
    let browser = Arc::new(Browser::new(ssh(&place, sftp::Options::new(place.server())).await));
    let open = || async { Edit::open(browser.clone(), &base, "/f.txt", &Progress::default()).await.unwrap() };

    // Not uploaded, and nobody has agreed to lose it
    let edit = open().await;
    std::fs::write(edit.copy(), "mine").unwrap();
    // Saved next to it by the program
    std::fs::write(edit.copy().with_file_name("f.xcf"), "layers").unwrap();
    std::fs::write(edit.copy().with_file_name(".~lock.f.txt#"), "").unwrap();
    let (mut kept, there) = edit.finish(&safe, false).await.unwrap();
    kept.sort();
    assert_eq!((kept, there), (vec!["f.txt".to_string(), "f.xcf".to_string()], safe.clone()));
    assert_eq!(std::fs::read(safe.join("f.txt")).unwrap(), b"mine");
    assert!(names(&base).is_empty());

    // The program ends without a word, once with changes and once without
    let (with, without) = (open().await, open().await);
    std::fs::write(with.copy(), "mine, too").unwrap();
    std::fs::create_dir(base.join("half")).unwrap();
    std::fs::write(base.join("half/f.txt"), "o").unwrap();
    drop((with, without));
    assert_eq!(Edit::tidy(&base, &safe), Some((vec!["f (2).txt".to_string()], safe.clone())));
    assert_eq!(std::fs::read(safe.join("f (2).txt")).unwrap(), b"mine, too");
    assert_eq!(std::fs::read(safe.join("f.txt")).unwrap(), b"mine");
    assert!(names(&base).is_empty(), "{:?}", names(&base));
    assert_eq!(Edit::tidy(&base, &safe), None);

    // What was uploaded is not taken for a change
    let edit = open().await;
    std::fs::write(edit.copy(), "uploaded").unwrap();
    edit.upload(false).await.unwrap();
    drop(edit);
    assert_eq!(Edit::tidy(&base, &safe), None);
}
