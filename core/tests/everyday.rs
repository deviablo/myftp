//! The same day at work on every kind of server.

mod common;

use std::sync::Arc;

use common::*;
use ftp_core::{remove_tree, Connector, Download, Error, Kind, Progress, Protocol, Upload};

const BIG: usize = 3_000_001;

/// Names that trip up careless programs.
const NAMES: [&str; 6] = ["with space.txt", "-dash", "ümläut 日本.txt", ".hidden", "a;b=c; d", "100%.txt"];

async fn a_day(place: &Place, connector: Connector, expect: Protocol) {
    let connector = Arc::new(connector);
    let mut remote = connector.connect().await.unwrap();
    assert_eq!(remote.protocol(), expect);
    assert_eq!(remote.home().await.unwrap(), "/");
    assert_eq!(remote.list("/").await.unwrap(), []);

    // Folders
    remote.create_folder("/www").await.unwrap();
    assert!(matches!(remote.create_folder("/www").await, Err(Error::Exists)));
    assert!(matches!(remote.list("/nope").await, Err(Error::NotFound | Error::Server(_))));
    assert_eq!(remote.stat("/www").await.unwrap().kind, Kind::Folder);
    assert!(matches!(remote.stat("/nope").await, Err(Error::NotFound)));
    assert!(matches!(remote.create_folder("/x\r\nDELE y").await, Err(Error::BadName)));

    // Up
    let mut line = line(&connector);
    let big = content(BIG);
    std::fs::write(place.here("big"), &big).unwrap();
    std::fs::write(place.here("empty"), "").unwrap();
    let progress = Progress::default();
    Upload::new(place.here("big"), "/www/big", false).run(&mut line, &progress).await.unwrap();
    assert_eq!(progress.done(), BIG as u64);
    Upload::new(place.here("empty"), "/www/empty", false).run(&mut line, &Progress::default()).await.unwrap();
    assert!(std::fs::read(place.server().join("www/big")).unwrap() == big);
    assert_eq!(names(&place.server().join("www")), ["big", "empty"], "nothing temporary stays behind");

    // An existing file is not replaced unasked
    std::fs::write(place.here("new"), "new").unwrap();
    assert!(matches!(Upload::new(place.here("new"), "/www/big", false).run(&mut line, &Progress::default()).await, Err(Error::Exists)));
    assert!(std::fs::read(place.server().join("www/big")).unwrap() == big);
    Upload::new(place.here("new"), "/www/empty", true).run(&mut line, &Progress::default()).await.unwrap();
    assert_eq!(std::fs::read_to_string(place.server().join("www/empty")).unwrap(), "new");

    // Down
    let progress = Progress::default();
    Download::new("/www/big", place.here("copy"), false).run(&mut line, &progress).await.unwrap();
    assert!(std::fs::read(place.here("copy")).unwrap() == big);
    assert_eq!(progress.done(), BIG as u64);
    assert!(matches!(Download::new("/www/empty", place.here("copy"), false).run(&mut line, &Progress::default()).await, Err(Error::Exists)));
    Download::new("/www/empty", place.here("copy"), true).run(&mut line, &Progress::default()).await.unwrap();
    assert_eq!(std::fs::read_to_string(place.here("copy")).unwrap(), "new");
    assert!(matches!(Download::new("/www/nope", place.here("nope"), false).run(&mut line, &Progress::default()).await, Err(Error::NotFound)));
    assert!(matches!(Download::new("/www", place.here("nope"), false).run(&mut line, &Progress::default()).await, Err(Error::NotAFile)));
    assert_eq!(names(&place.dir.path().join("here")), ["big", "copy", "empty", "new"]);

    // Awkward names, there and back
    for name in NAMES {
        let path = format!("/www/{name}");
        Upload::new(place.here("new"), &path, false).run(&mut line, &Progress::default()).await.unwrap_or_else(|e| panic!("{name}: {e}"));
        Download::new(&path, place.here("named"), true).run(&mut line, &Progress::default()).await.unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    let listed = remote.list("/www").await.unwrap();
    for name in NAMES {
        let entry = listed.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("{name} is missing in {listed:?}"));
        assert_eq!((entry.kind, entry.size), (Kind::File, Some(3)), "{name}");
    }
    assert_eq!(listed.len(), NAMES.len() + 2);

    // Rename
    remote.rename("/www/-dash", "/www/dash").await.unwrap();
    assert!(matches!(remote.rename("/www/dash", "/www/big").await, Err(Error::Exists)));
    assert!(std::fs::read(place.server().join("www/big")).unwrap() == big);

    // Delete with everything in it, but not what a link points to
    std::fs::create_dir_all(place.server().join("www/deep/er")).unwrap();
    std::fs::write(place.server().join("www/deep/er/file"), "").unwrap();
    std::fs::create_dir(place.server().join("precious")).unwrap();
    std::fs::write(place.server().join("precious/photo"), "").unwrap();
    std::os::unix::fs::symlink("../precious", place.server().join("www/link")).unwrap();
    let www = remote.list("/").await.unwrap().into_iter().find(|e| e.name == "www").unwrap();
    let progress = Progress::default();
    remove_tree(remote.as_mut(), "/", &www, &progress).await.unwrap();
    assert_eq!(place.names(), ["precious"]);
    assert_eq!(names(&place.server().join("precious")), ["photo"]);
    assert_eq!(progress.done(), 3 + 1 + 3 + NAMES.len() as u64);

    remote.keep_alive().await.unwrap();
    remote.close().await;
    line.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn over_sftp() {
    let place = Place::new();
    let port = sftp::start(sftp::Options::new(place.server())).await;
    let connector = Connector::new(account(Protocol::Sftp, port), place.trust.clone());
    accept(&connector, &place.trust).await;
    a_day(&place, connector, Protocol::Sftp).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn over_sftp_without_extensions() {
    let place = Place::new();
    let port = sftp::start(sftp::Options { posix_rename: false, ..sftp::Options::new(place.server()) }).await;
    let connector = Connector::new(account(Protocol::Auto, port), place.trust.clone());
    accept(&connector, &place.trust).await;
    a_day(&place, connector, Protocol::Sftp).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn over_ftps() {
    let place = Place::new();
    let (port, ca) = modern_ftp::encrypted(place.server(), place.dir.path(), modern_ftp::Certificate { names: vec!["127.0.0.1"], expired: false }).await;
    let connector = Connector::new(account(Protocol::Auto, port), place.trust.clone()).with_authority(ca);
    a_day(&place, connector, Protocol::Ftps).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn over_ftp() {
    let place = Place::new();
    let port = modern_ftp::plain(place.server()).await;
    a_day(&place, Connector::new(account(Protocol::Ftp, port), place.trust.clone()), Protocol::Ftp).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn over_old_ftp() {
    let place = Place::new();
    let port = old_ftp::start(old_ftp::Options::new(place.server())).await;
    a_day(&place, Connector::new(account(Protocol::Ftp, port), place.trust.clone()), Protocol::Ftp).await;
}

/// Names that are not UTF-8 must be found again under exactly the same bytes.
async fn odd_names(place: &Place, connector: Connector) {
    use std::os::unix::ffi::OsStrExt;
    let connector = Arc::new(connector);
    let folder = place.server().join(std::ffi::OsStr::from_bytes(b"B\xFCcher"));
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join(std::ffi::OsStr::from_bytes(b"\xC4.txt")), "old").unwrap();
    std::fs::write(folder.join("Ö.txt"), "modern").unwrap();
    let mut remote = connector.connect().await.unwrap();
    let top = remote.list("/").await.unwrap();
    assert_eq!(top[0].name, "Bücher");
    let mut inside: Vec<_> = remote.list("/Bücher").await.unwrap().into_iter().map(|e| e.name).collect();
    inside.sort();
    assert_eq!(inside, ["Ä.txt", "Ö.txt"]);
    // Also over the separate connection for transfers.
    Download::new("/Bücher/Ä.txt", place.here("a"), false).run(&mut line(&connector), &Progress::default()).await.unwrap();
    assert_eq!(std::fs::read_to_string(place.here("a")).unwrap(), "old");
    remove_tree(remote.as_mut(), "/", &top[0], &Progress::default()).await.unwrap();
    assert_eq!(place.names(), [""; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn odd_names_over_sftp() {
    let place = Place::new();
    let port = sftp::start(sftp::Options::new(place.server())).await;
    let connector = Connector::new(account(Protocol::Sftp, port), place.trust.clone());
    accept(&connector, &place.trust).await;
    odd_names(&place, connector).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn odd_names_over_old_ftp() {
    let place = Place::new();
    let port = old_ftp::start(old_ftp::Options::new(place.server())).await;
    odd_names(&place, Connector::new(account(Protocol::Ftp, port), place.trust.clone())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn links_say_what_is_behind_them() {
    let place = Place::new();
    std::fs::create_dir(place.server().join("folder")).unwrap();
    std::fs::write(place.server().join("file"), "12345").unwrap();
    for (target, link) in [("folder", "to-folder"), ("file", "to-file"), ("nowhere", "to-nowhere")] {
        std::os::unix::fs::symlink(target, place.server().join(link)).unwrap();
    }
    let ssh = Connector::new(account(Protocol::Sftp, sftp::start(sftp::Options::new(place.server())).await), place.trust.clone());
    accept(&ssh, &place.trust).await;
    let ftp = Connector::new(account(Protocol::Ftp, old_ftp::start(old_ftp::Options::new(place.server())).await), place.trust.clone());
    for connector in [ssh, ftp] {
        let list = connector.connect().await.unwrap().list("/").await.unwrap();
        let get = |name: &str| list.iter().find(|e| e.name == name).map(|e| (e.kind, e.link.as_deref(), e.size)).unwrap();
        assert_eq!(get("to-folder"), (Kind::Folder, Some("folder"), None));
        assert_eq!(get("to-file"), (Kind::File, Some("file"), Some(5)));
        assert_eq!(get("to-nowhere"), (Kind::Other, Some("nowhere"), None));
        assert_eq!(get("file"), (Kind::File, None, Some(5)));
    }
}
