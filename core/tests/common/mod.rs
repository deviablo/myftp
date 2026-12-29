//! Real servers on this computer, each with its own empty folder.
#![allow(dead_code)]

pub mod old_ftp;
pub mod sftp;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ftp_core::{Account, Connector, Error, Line, Protocol, Trust};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const USER: &str = "anna";
pub const PASSWORD: &str = "se/cret";

/// A folder for the server and one for this side.
pub struct Place {
    pub dir: TempDir,
    pub trust: Arc<Trust>,
}

impl Place {
    pub fn new() -> Place {
        let dir = TempDir::new().unwrap();
        for sub in ["server", "here"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        let trust = Arc::new(Trust::new(dir.path().join("trusted")));
        Place { dir, trust }
    }

    pub fn server(&self) -> PathBuf {
        self.dir.path().join("server")
    }

    pub fn here(&self, name: &str) -> PathBuf {
        self.dir.path().join("here").join(name)
    }

    /// Names in the server's folder, sorted.
    pub fn names(&self) -> Vec<String> {
        names(&self.server())
    }
}

pub fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

pub fn account(protocol: Protocol, port: u16) -> Account {
    Account { host: "127.0.0.1".into(), port: Some(port), protocol, user: USER.into(), password: Some(PASSWORD.into()), ..Default::default() }
}

/// Says yes to the key of a new server, as somebody would who has compared it.
pub async fn accept(connector: &Connector, trust: &Trust) {
    match connector.connect().await {
        Err(Error::UnknownKey { host, port, key, .. }) => trust.accept_key(&host, port, &key).unwrap(),
        Err(Error::UntrustedCertificate { host, port, fingerprint, .. }) => trust.accept_certificate(&host, port, &fingerprint).unwrap(),
        Err(e) => panic!("expected a question about trust, got {e:?}"),
        Ok(_) => panic!("connected without asking"),
    }
}

pub fn line(connector: &Arc<Connector>) -> Line {
    Line::new(connector.clone()).with_pauses(vec![Duration::from_millis(10); 3])
}

/// Content in which every misplaced piece shows.
pub fn content(length: usize) -> Vec<u8> {
    (0..length as u64 / 8 + 1).flat_map(|i| (i.wrapping_mul(0x9E37_79B9_7F4A_7C15)).to_le_bytes()).take(length).collect()
}

/// Passes everything on, but cuts the first connections after the given number of bytes.
pub async fn cutting_proxy(to: u16, cuts: &[u64]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cuts = Arc::new(Mutex::new(VecDeque::from(cuts.to_vec())));
    tokio::spawn(async move {
        while let Ok((mut near, _)) = listener.accept().await {
            let mut left = cuts.lock().unwrap().pop_front().unwrap_or(u64::MAX);
            tokio::spawn(async move {
                let mut far = TcpStream::connect(("127.0.0.1", to)).await.unwrap();
                let (mut a, mut b) = (vec![0; 16384], vec![0; 16384]);
                loop {
                    let n = tokio::select! {
                        n = near.read(&mut a) => match n { Ok(n) if n > 0 && far.write_all(&a[..n]).await.is_ok() => n, _ => return },
                        n = far.read(&mut b) => match n { Ok(n) if n > 0 && near.write_all(&b[..n]).await.is_ok() => n, _ => return },
                    };
                    left = left.saturating_sub(n as u64);
                    if left == 0 {
                        return;
                    }
                }
            });
        }
    });
    port
}

pub mod modern_ftp {
    //! libunftp, a complete FTP server that others have written.
    use super::*;
    use unftp_core::auth::{AuthenticationError, Authenticator, Credentials, Principal};
    use libunftp::options::FtpsRequired;
    use libunftp::ServerBuilder;
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};

    #[derive(Debug)]
    struct Login;

    #[async_trait::async_trait]
    impl Authenticator for Login {
        async fn authenticate(&self, user: &str, creds: &Credentials) -> Result<Principal, AuthenticationError> {
            if user == USER && creds.password.as_deref() == Some(PASSWORD) {
                Ok(Principal { username: user.into() })
            } else {
                Err(AuthenticationError::BadPassword)
            }
        }
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    async fn up(port: u16) {
        for _ in 0..200 {
            if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the FTP server does not start");
    }

    pub async fn plain(root: PathBuf) -> u16 {
        let port = free_port();
        let server = ServerBuilder::with_authenticator(Box::new(move || unftp_sbe_fs::Filesystem::new(root.clone()).unwrap()), Arc::new(Login)).build().unwrap();
        tokio::spawn(server.listen(format!("127.0.0.1:{port}")));
        up(port).await;
        port
    }

    pub struct Certificate {
        pub names: Vec<&'static str>,
        pub expired: bool,
    }

    /// Returns the port and the authority that has issued the certificate.
    pub async fn encrypted(root: PathBuf, files: &Path, cert: Certificate) -> (u16, Vec<u8>) {
        let mut ca = CertificateParams::new(Vec::new()).unwrap();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
        let mut params = CertificateParams::new(cert.names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).unwrap();
        if cert.expired {
            params.not_before = rcgen::date_time_ymd(2020, 1, 1);
            params.not_after = rcgen::date_time_ymd(2021, 1, 1);
        }
        let key = KeyPair::generate().unwrap();
        let signed = params.signed_by(&key, &ca).unwrap();
        let port = free_port();
        let (cert_file, key_file) = (files.join(format!("{port}.crt")), files.join(format!("{port}.key")));
        std::fs::write(&cert_file, signed.pem()).unwrap();
        std::fs::write(&key_file, key.serialize_pem()).unwrap();
        let server = ServerBuilder::with_authenticator(Box::new(move || unftp_sbe_fs::Filesystem::new(root.clone()).unwrap()), Arc::new(Login))
            .ftps(cert_file, key_file)
            // Proves that really everything is encrypted, the files too.
            .ftps_required(FtpsRequired::All, FtpsRequired::All)
            .build()
            .unwrap();
        tokio::spawn(server.listen(format!("127.0.0.1:{port}")));
        up(port).await;
        (port, ca.der().to_vec())
    }
}
