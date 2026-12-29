//! Logging in, and whom to believe.

mod common;

use std::sync::Arc;

use common::*;
use ftp_core::{Account, CertificateProblem, Connector, Error, Protocol, Remote, Result, Trust};
use russh::keys::{Algorithm, EcdsaCurve};

fn error(result: Result<Box<dyn Remote>>) -> Error {
    match result {
        Ok(_) => panic!("connected"),
        Err(e) => e,
    }
}

async fn free_port() -> u16 {
    tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_key_is_a_question_and_a_changed_one_an_alarm() {
    let place = Place::new();
    let first = sftp::Options::new(place.server());
    let port = sftp::start(first.clone()).await;
    let connector = Connector::new(account(Protocol::Sftp, port), place.trust.clone());
    let Error::UnknownKey { fingerprint, key, host, .. } = error(connector.connect().await) else { panic!() };
    assert!(fingerprint.starts_with("SHA256:"));
    // Asking changes nothing by itself.
    assert!(matches!(error(connector.connect().await), Error::UnknownKey { .. }));
    place.trust.accept_key(&host, port, &key).unwrap();
    connector.connect().await.unwrap();
    // Accepted for good, not only until the app closes.
    let later = Arc::new(Trust::new(place.dir.path().join("trusted")));
    Connector::new(account(Protocol::Sftp, port), later).connect().await.unwrap();

    // Another server in the same place: with a key of the same kind, or of another one.
    for algorithm in [Algorithm::Ed25519, Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 }] {
        let impostor = sftp::start(sftp::Options { keys: vec![sftp::new_key(algorithm)], ..first.clone() }).await;
        place.trust.accept_key(&host, impostor, &key).unwrap();
        let connector = Connector::new(account(Protocol::Auto, impostor), place.trust.clone());
        let Error::KeyChanged { key: new, .. } = error(connector.connect().await) else { panic!() };
        // Automatic must not go looking for something weaker then.
        let search = Connector::new(Account { port: None, ..account(Protocol::Auto, 0) }, place.trust.clone()).with_ports(impostor, modern_ftp::plain(place.server()).await);
        assert!(matches!(error(search.connect().await), Error::KeyChanged { .. }));
        // A server that was really set up anew can be accepted, but only on purpose.
        place.trust.accept_key(&host, impostor, &new).unwrap();
        connector.connect().await.unwrap();
    }
    place.trust.forget(&host, port).unwrap();
    assert!(matches!(error(connector.connect().await), Error::UnknownKey { .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_with_several_keys_is_recognised_by_the_known_one() {
    let place = Place::new();
    let ecdsa = sftp::new_key(Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 });
    let port = sftp::start(sftp::Options { keys: vec![sftp::new_key(Algorithm::Ed25519), ecdsa.clone()], ..sftp::Options::new(place.server()) }).await;
    // As ssh in the terminal has written it down.
    let known = place.dir.path().join("known_hosts");
    std::fs::write(&known, format!("# mine\n[127.0.0.1]:{port} {}\n", ecdsa.public_key().to_openssh().unwrap())).unwrap();
    let trust = Arc::new(Trust::new(place.dir.path().join("t")).with_ssh_file(known));
    Connector::new(account(Protocol::Sftp, port), trust).connect().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_trust_file_is_not_an_empty_one() {
    let place = Place::new();
    let port = sftp::start(sftp::Options::new(place.server())).await;
    // A folder in its place stands for any reason why it cannot be read.
    let trust = Arc::new(Trust::new(place.server()));
    assert!(matches!(error(Connector::new(account(Protocol::Sftp, port), trust).connect().await), Error::Local(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn ways_to_log_in_over_sftp() {
    let place = Place::new();
    let plain = sftp::new_key(Algorithm::Ed25519);
    let options = sftp::Options { allowed_key: Some(plain.public_key().clone()), ..sftp::Options::new(place.server()) };
    let port = sftp::start(options.clone()).await;
    let base = account(Protocol::Sftp, port);
    accept(&Connector::new(base.clone(), place.trust.clone()), &place.trust).await;
    let attempt = |account: Account| {
        let connector = Connector::new(account, place.trust.clone());
        async move { connector.connect().await }
    };
    assert!(matches!(error(attempt(Account { password: Some("wrong".into()), ..base.clone() }).await), Error::LoginFailed));
    assert!(matches!(error(attempt(Account { password: None, ..base.clone() }).await), Error::LoginFailed));

    let file = place.dir.path().join("key");
    let by_key = Account { password: None, key_file: Some(file.clone()), ..base.clone() };
    assert!(matches!(error(attempt(by_key.clone()).await), Error::BadKeyFile(_)));
    std::fs::write(&file, plain.to_openssh(Default::default()).unwrap().as_bytes()).unwrap();
    attempt(by_key.clone()).await.unwrap();
    std::fs::write(&file, plain.encrypt(&mut rand::rng(), "open sesame").unwrap().to_openssh(Default::default()).unwrap().as_bytes()).unwrap();
    assert!(matches!(error(attempt(by_key.clone()).await), Error::KeyNeedsPassphrase));
    assert!(matches!(error(attempt(Account { passphrase: Some("wrong".into()), ..by_key.clone() }).await), Error::KeyNeedsPassphrase));
    attempt(Account { passphrase: Some("open sesame".into()), ..by_key }).await.unwrap();

    // The server only takes the password as the answer to a question.
    let port = sftp::start(sftp::Options { interactive_only: true, ..options }).await;
    let base = account(Protocol::Sftp, port);
    accept(&Connector::new(base.clone(), place.trust.clone()), &place.trust).await;
    attempt(base.clone()).await.unwrap();
    assert!(matches!(error(attempt(Account { password: Some("wrong".into()), ..base }).await), Error::LoginFailed));
}

#[tokio::test(flavor = "multi_thread")]
async fn certificates() {
    let place = Place::new();
    let serve = |names: Vec<&'static str>, expired| {
        let (server, files) = (place.server(), place.dir.path().to_path_buf());
        async move { modern_ftp::encrypted(server, &files, modern_ftp::Certificate { names, expired }).await }
    };
    let connect = |port: u16, ca: Option<Vec<u8>>| {
        let connector = Connector::new(account(Protocol::Ftps, port), place.trust.clone());
        ca.into_iter().fold(connector, Connector::with_authority)
    };
    let (port, ca) = serve(vec!["127.0.0.1"], false).await;
    connect(port, Some(ca)).connect().await.unwrap();

    let reason = |e: Error| match e {
        Error::UntrustedCertificate { reason, changed: false, .. } => reason,
        e => panic!("{e:?}"),
    };
    assert_eq!(reason(error(connect(port, None).connect().await)), CertificateProblem::UnknownIssuer);
    let (other, ca) = serve(vec!["example.org"], false).await;
    assert_eq!(reason(error(connect(other, Some(ca)).connect().await)), CertificateProblem::WrongName);
    let (expired, ca) = serve(vec!["127.0.0.1"], true).await;
    assert_eq!(reason(error(connect(expired, Some(ca)).connect().await)), CertificateProblem::Expired);

    // Accepted by hand it works, files included. Any other certificate raises the question again.
    let connector = connect(port, None);
    accept(&connector, &place.trust).await;
    assert_eq!(connector.connect().await.unwrap().list("/").await.unwrap(), []);
    place.trust.accept_certificate("127.0.0.1", port, "AB:CD").unwrap();
    assert!(matches!(error(connector.connect().await), Error::UntrustedCertificate { changed: true, .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn automatic_finds_the_way_but_never_an_unencrypted_one() {
    let place = Place::new();
    let ssh = sftp::start(sftp::Options::new(place.server())).await;
    let (ftps, ca) = modern_ftp::encrypted(place.server(), place.dir.path(), modern_ftp::Certificate { names: vec!["127.0.0.1"], expired: false }).await;
    let old = old_ftp::Options::new(place.server());
    let log = old.log.clone();
    let ftp = old_ftp::start(old).await;
    let nothing = free_port().await;
    let auto = |user: &str, sftp, ftp| Connector::new(Account { port: None, user: user.into(), ..account(Protocol::Auto, 0) }, place.trust.clone()).with_ports(sftp, ftp).with_authority(ca.clone());
    accept(&auto(USER, ssh, ftps), &place.trust).await;

    assert_eq!(auto(USER, ssh, ftps).connect().await.unwrap().protocol(), Protocol::Sftp);
    let connector = auto(USER, nothing, ftps);
    assert_eq!(connector.connect().await.unwrap().protocol(), Protocol::Ftps);
    assert_eq!(connector.connect().await.unwrap().protocol(), Protocol::Ftps, "the second time from memory");
    assert!(matches!(error(auto(USER, nothing, nothing).connect().await), Error::Unreachable));
    assert!(matches!(error(auto("nobody", ssh, ftps).connect().await), Error::LoginFailed));
    assert!(matches!(error(auto("nobody", ssh, nothing).connect().await), Error::LoginFailed));

    // Only unencrypted FTP there: say so, and above all do not send the password.
    assert!(matches!(error(auto(USER, nothing, ftp).connect().await), Error::NoEncryption));
    for protocol in [Protocol::Auto, Protocol::Ftps] {
        assert!(matches!(error(Connector::new(account(protocol, ftp), place.trust.clone()).connect().await), Error::NoEncryption));
    }
    assert!(log.lock().unwrap().iter().all(|c| c.starts_with("AUTH")), "{log:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_doors() {
    let place = Place::new();
    let ssh = sftp::start(sftp::Options::new(place.server())).await;
    let ftp = modern_ftp::plain(place.server()).await;
    let connect = |a: Account| Connector::new(a, place.trust.clone());
    assert!(matches!(error(connect(account(Protocol::Ftp, ssh)).connect().await), Error::WrongProtocol));
    assert!(matches!(error(connect(account(Protocol::Sftp, ftp)).connect().await), Error::WrongProtocol));
    assert!(matches!(error(connect(account(Protocol::Sftp, free_port().await)).connect().await), Error::Unreachable));
    assert!(matches!(error(connect(Account { host: "does-not-exist.invalid".into(), ..account(Protocol::Sftp, 22) }).connect().await), Error::UnknownHost));
    assert!(matches!(error(connect(Account { password: Some("wrong".into()), ..account(Protocol::Ftp, ftp) }).connect().await), Error::LoginFailed));
}

#[test]
fn passwords_stay_out_of_logs() {
    let account = Account { passphrase: Some(PASSWORD.into()), ..account(Protocol::Sftp, 1) };
    assert!(!format!("{account:?}").contains(PASSWORD));
}
