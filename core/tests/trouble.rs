//! Transfers when things go wrong. The rule for all of them: what was whole stays whole.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use ftp_core::{Connector, Download, Error, Progress, Protocol, Remote, Side, Upload};

const BIG: usize = 5_000_003;

async fn ssh(place: &Place, port: u16) -> Arc<Connector> {
    let connector = Connector::new(account(Protocol::Sftp, port), place.trust.clone());
    accept(&connector, &place.trust).await;
    Arc::new(connector)
}

fn ftp(place: &Place, port: u16) -> Arc<Connector> {
    Arc::new(Connector::new(account(Protocol::Ftp, port), place.trust.clone()))
}

/// SFTP behind a proxy that cuts the first connections. One more cut goes to accepting the key.
async fn cut_ssh(place: &Place, options: sftp::Options, cuts: &[u64]) -> Arc<Connector> {
    let port = sftp::start(options).await;
    ssh(place, cutting_proxy(port, &[&[u64::MAX], cuts].concat()).await).await
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_goes_on_after_lost_connections() {
    let place = Place::new();
    let big = content(BIG);
    std::fs::write(place.here("big"), &big).unwrap();
    std::fs::write(place.server().join("big"), "old").unwrap();
    // Five cuts, more than there are pauses: each time something got through, so it must not give up.
    let connector = cut_ssh(&place, sftp::Options::new(place.server()), &[1_500_000; 5]).await;
    Upload::new(place.here("big"), "/big", true).run(&mut line(&connector), &Progress::default()).await.unwrap();
    assert!(std::fs::read(place.server().join("big")).unwrap() == big);
    assert_eq!(place.names(), ["big"]);

    let connector = cut_ssh(&place, sftp::Options::new(place.server()), &[1_500_000; 5]).await;
    Download::new("/big", place.here("copy"), false).run(&mut line(&connector), &Progress::default()).await.unwrap();
    assert!(std::fs::read(place.here("copy")).unwrap() == big);
    assert_eq!(names(&place.dir.path().join("here")), ["big", "copy"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_goes_on_after_lost_connections() {
    for can_resume in [true, false] {
        let place = Place::new();
        let big = content(BIG);
        std::fs::write(place.here("big"), &big).unwrap();
        std::fs::write(place.server().join("big"), "old").unwrap();
        let options = old_ftp::Options { can_resume, ..old_ftp::Options::new(place.server()) };
        options.cuts.lock().unwrap().extend([1_000_000, 1_500_000]);
        let connector = ftp(&place, old_ftp::start(options.clone()).await);
        Upload::new(place.here("big"), "/big", true).run(&mut line(&connector), &Progress::default()).await.unwrap();
        assert!(std::fs::read(place.server().join("big")).unwrap() == big);
        assert_eq!(place.names(), ["big"]);

        options.cuts.lock().unwrap().extend([1_000_000, 1_500_000]);
        Download::new("/big", place.here("copy"), false).run(&mut line(&connector), &Progress::default()).await.unwrap();
        assert!(std::fs::read(place.here("copy")).unwrap() == big);
        let resumed = options.log.lock().unwrap().iter().filter(|c| c.starts_with("REST")).count();
        assert!(resumed >= 4, "{resumed}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn giving_up_leaves_the_old_file_and_a_retry_goes_on() {
    let place = Place::new();
    let big = content(BIG);
    std::fs::write(place.here("big"), &big).unwrap();
    std::fs::write(place.server().join("big"), "old").unwrap();
    // After the first cut nothing gets through any more, not even a greeting; later the network is back.
    let connector = cut_ssh(&place, sftp::Options::new(place.server()), &[2_000_000, 1, 1, 1]).await;
    let mut line = line(&connector);
    let mut upload = Upload::new(place.here("big"), "/big", true);
    assert!(matches!(upload.run(&mut line, &Progress::default()).await, Err(Error::ConnectionLost)));
    assert_eq!(std::fs::read_to_string(place.server().join("big")).unwrap(), "old");
    assert_eq!(place.names().len(), 2);
    upload.run(&mut line, &Progress::default()).await.unwrap();
    assert!(std::fs::read(place.server().join("big")).unwrap() == big);
    assert_eq!(place.names(), ["big"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_break_while_the_file_takes_its_place() {
    // The server renames or deletes, but the answer never arrives.
    for (command, renames_over) in [("RNTO", true), ("RNTO", false), ("DELE", false)] {
        for old in [true, false] {
            let place = Place::new();
            std::fs::write(place.here("new"), "new").unwrap();
            if old {
                std::fs::write(place.server().join("file"), "old").unwrap();
            }
            let options = old_ftp::Options { renames_over, ..old_ftp::Options::new(place.server()) };
            *options.cut_after.lock().unwrap() = Some(command);
            let connector = ftp(&place, old_ftp::start(options).await);
            Upload::new(place.here("new"), "/file", old).run(&mut line(&connector), &Progress::default()).await.unwrap_or_else(|e| panic!("{command} {renames_over} {old}: {e}"));
            assert_eq!(std::fs::read_to_string(place.server().join("file")).unwrap(), "new");
            assert_eq!(place.names(), ["file"], "{command} {renames_over} {old}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling() {
    let place = Place::new();
    std::fs::write(place.here("big"), content(60_000_000)).unwrap();
    std::fs::write(place.server().join("big"), "old").unwrap();
    let connectors = [ssh(&place, sftp::start(sftp::Options::new(place.server())).await).await, ftp(&place, modern_ftp::plain(place.server()).await)];
    for connector in connectors {
        let mut line = line(&connector);
        let progress = Progress::default();
        let mut upload = Upload::new(place.here("big"), "/big", true);
        let watch = async {
            while progress.done() < 500_000 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            progress.cancel();
        };
        let (result, _) = tokio::join!(upload.run(&mut line, &progress), watch);
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        upload.discard(&mut line).await.unwrap();
        assert_eq!(place.names(), ["big"]);
        assert_eq!(std::fs::read_to_string(place.server().join("big")).unwrap(), "old");
        // The same connection is still good for something else.
        let mut download = Download::new("/big", place.here("small"), true);
        download.run(&mut line, &Progress::default()).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_disk_is_named_and_spares_the_old_file() {
    let place = Place::new();
    std::fs::write(place.here("big"), content(BIG)).unwrap();
    std::fs::write(place.server().join("big"), "old").unwrap();
    let options = sftp::Options { room: Some(Arc::new(AtomicU64::new(1_000_000))), ..sftp::Options::new(place.server()) };
    let old = old_ftp::Options { full_after: Some(1_000_000), ..old_ftp::Options::new(place.server()) };
    for connector in [ssh(&place, sftp::start(options).await).await, ftp(&place, old_ftp::start(old).await)] {
        let mut line = line(&connector);
        let mut upload = Upload::new(place.here("big"), "/big", true);
        let result = upload.run(&mut line, &Progress::default()).await;
        assert!(matches!(result, Err(Error::DiskFull(Side::Server))), "{result:?}");
        assert_eq!(std::fs::read_to_string(place.server().join("big")).unwrap(), "old");
        upload.discard(&mut line).await.unwrap();
        assert_eq!(place.names(), ["big"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unexplained_failure_is_no_success() {
    let place = Place::new();
    std::fs::write(place.here("big"), content(BIG)).unwrap();
    let options = sftp::Options { room: Some(Arc::new(AtomicU64::new(BIG as u64 - 10))), tells_room: false, ..sftp::Options::new(place.server()) };
    let connector = ssh(&place, sftp::start(options).await).await;
    let result = Upload::new(place.here("big"), "/big", false).run(&mut line(&connector), &Progress::default()).await;
    assert!(matches!(result, Err(Error::Server(_))), "{result:?}");
    assert!(!place.server().join("big").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn strict_servers_get_the_file_directly() {
    let place = Place::new();
    std::fs::write(place.here("new"), "new").unwrap();
    for options in [sftp::Options { no_new_files: true, ..sftp::Options::new(place.server()) }, sftp::Options { no_renaming: true, ..sftp::Options::new(place.server()) }] {
        std::fs::write(place.server().join("file"), "much older").unwrap();
        let connector = ssh(&place, sftp::start(options.clone()).await).await;
        Upload::new(place.here("new"), "/file", true).run(&mut line(&connector), &Progress::default()).await.unwrap();
        assert_eq!(std::fs::read_to_string(place.server().join("file")).unwrap(), "new");
        if options.no_new_files {
            let result = Upload::new(place.here("new"), "/other", false).run(&mut line(&connector), &Progress::default()).await;
            assert!(matches!(result, Err(Error::PermissionDenied)), "{result:?}");
        }
        assert_eq!(place.names(), ["file"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replacing_keeps_permissions_and_links() {
    let place = Place::new();
    std::fs::write(place.here("new"), "new").unwrap();
    std::fs::create_dir(place.server().join("real")).unwrap();
    for connector in [ssh(&place, sftp::start(sftp::Options::new(place.server())).await).await, ftp(&place, old_ftp::start(old_ftp::Options::new(place.server())).await)] {
        let real = place.server().join("real/script");
        std::fs::write(&real, "old").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o750)).unwrap();
        let _ = std::fs::remove_file(place.server().join("link"));
        std::os::unix::fs::symlink("real/script", place.server().join("link")).unwrap();
        Upload::new(place.here("new"), "/link", true).run(&mut line(&connector), &Progress::default()).await.unwrap();
        assert!(place.server().join("link").is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o750);
        assert_eq!(names(&place.server().join("real")), ["script"]);
    }
    // And the same on this side.
    let real = place.here("script");
    std::fs::write(&real, "old").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink("script", place.here("link")).unwrap();
    let connector = ftp(&place, modern_ftp::plain(place.server()).await);
    Download::new("/real/script", place.here("link"), true).run(&mut line(&connector), &Progress::default()).await.unwrap();
    assert!(place.here("link").is_symlink());
    assert_eq!((std::fs::read_to_string(&real).unwrap().as_str(), std::fs::metadata(&real).unwrap().permissions().mode() & 0o777), ("new", 0o700));
}

#[tokio::test(flavor = "multi_thread")]
async fn permissions_can_be_set() {
    let place = Place::new();
    std::fs::write(place.server().join("file"), "").unwrap();
    let mut remote = ssh(&place, sftp::start(sftp::Options::new(place.server())).await).await.connect().await.unwrap();
    remote.set_mode("/file", 0o640).await.unwrap();
    assert_eq!(remote.stat("/file").await.unwrap().mode, Some(0o640));
    // This one does not know the command and has to say so.
    let mut remote: Box<dyn Remote> = ftp(&place, old_ftp::start(old_ftp::Options::new(place.server())).await).connect().await.unwrap();
    assert!(matches!(remote.set_mode("/file", 0o600).await, Err(Error::Unsupported)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_changes_in_between_starts_over() {
    let place = Place::new();
    std::fs::write(place.here("big"), content(BIG)).unwrap();
    let connector = cut_ssh(&place, sftp::Options::new(place.server()), &[2_000_000, 1, 1, 1]).await;
    let mut line = line(&connector);
    let mut upload = Upload::new(place.here("big"), "/big", false);
    assert!(upload.run(&mut line, &Progress::default()).await.is_err());
    // Half of the first version must not end up in front of the second.
    let other = vec![7; BIG];
    std::fs::write(place.here("big"), &other).unwrap();
    upload.run(&mut line, &Progress::default()).await.unwrap();
    assert!(std::fs::read(place.server().join("big")).unwrap() == other);
    assert_eq!(place.names(), ["big"]);
}
