use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::TcpStream;

use crate::ftp::{keep_line_open, Ftp};
use crate::names::Names;
use crate::pretend::Pretend;
use crate::sftp::Sftp;
use crate::tls::Checker;
use crate::{Account, Error, Protocol, Remote, Result, Trust};

/// Opens connections to one server. Shared by the browser and all transfers, each of which gets its own connection.
pub struct Connector {
    account: Account,
    trust: Arc<Trust>,
    names: Names,
    /// What [`Protocol::Auto`] has found, so that later connections need not search again.
    found: Mutex<Option<(Protocol, u16)>>,
    ports: (u16, u16),
    authorities: Vec<Vec<u8>>,
    pretend: Option<Pretend>,
}

const DIAL: Duration = Duration::from_secs(10);
const LOGIN: Duration = Duration::from_secs(40);

impl Connector {
    pub fn new(account: Account, trust: Arc<Trust>) -> Connector {
        Connector { account, trust, names: Names::default(), found: Mutex::new(None), ports: (22, 21), authorities: Vec::new(), pretend: None }
    }

    /// Does not connect to anything, but shows a folder of this computer as if it were a server. For demonstrations.
    pub fn pretend(folder: PathBuf, protocol: Protocol) -> Connector {
        let mut c = Connector::new(Account::default(), Arc::new(Trust::new("/dev/null")));
        c.pretend = Some(Pretend::new(folder, protocol));
        c
    }

    /// Where to look for SFTP and FTP if the account names no port. For tests, which cannot use the real ones.
    #[doc(hidden)]
    pub fn with_ports(mut self, sftp: u16, ftp: u16) -> Connector {
        self.ports = (sftp, ftp);
        self
    }

    /// Trusts a certificate authority (DER) on top of those of the system.
    #[doc(hidden)]
    pub fn with_authority(mut self, der: Vec<u8>) -> Connector {
        self.authorities.push(der);
        self
    }

    pub async fn connect(&self) -> Result<Box<dyn Remote>> {
        if let Some(pretend) = &self.pretend {
            tokio::time::sleep(Duration::from_millis(500)).await;
            return Ok(Box::new(pretend.clone()));
        }
        let found = *self.found.lock().unwrap();
        let port = self.account.port;
        let (protocol, port) = match (found, self.account.protocol) {
            (Some(found), _) => found,
            (None, Protocol::Sftp) => (Protocol::Sftp, port.unwrap_or(self.ports.0)),
            (None, Protocol::Ftps) => (Protocol::Ftps, port.unwrap_or(self.ports.1)),
            (None, Protocol::Ftp) => (Protocol::Ftp, port.unwrap_or(self.ports.1)),
            (None, Protocol::Auto) => match port {
                Some(port) => (self.sniff(port).await?, port),
                None => return self.search().await,
            },
        };
        let remote = self.open(protocol, port).await?;
        *self.found.lock().unwrap() = Some((protocol, port));
        Ok(remote)
    }

    /// SFTP, then FTPS. Never on to plain FTP: that is for the user to decide.
    async fn search(&self) -> Result<Box<dyn Remote>> {
        // Known by its SSH key, so somebody may just be blocking the way to lead us elsewhere.
        let known = !self.trust.known_algorithms(&self.account.host, self.ports.0)?.is_empty();
        let first = match self.open(Protocol::Sftp, self.ports.0).await {
            Ok(remote) => {
                *self.found.lock().unwrap() = Some((Protocol::Sftp, self.ports.0));
                return Ok(remote);
            }
            Err(e @ (Error::Unreachable | Error::WrongProtocol | Error::ConnectionLost)) if known => return Err(e),
            // Many web hosts run SSH for themselves, but the account is only good for FTP.
            Err(e @ (Error::LoginFailed | Error::Unreachable | Error::WrongProtocol | Error::ConnectionLost | Error::Unsupported)) => e,
            // Above all a changed key: whoever causes that must not get us to try something weaker.
            Err(e) => return Err(e),
        };
        match self.open(Protocol::Ftps, self.ports.1).await {
            Ok(remote) => {
                *self.found.lock().unwrap() = Some((Protocol::Ftps, self.ports.1));
                Ok(remote)
            }
            // The server was there and said no, which tells more than the second door being closed.
            Err(Error::Unreachable | Error::WrongProtocol | Error::ConnectionLost | Error::NoEncryption) if matches!(first, Error::LoginFailed | Error::Unsupported) => Err(first),
            Err(e) => Err(e),
        }
    }

    async fn open(&self, protocol: Protocol, port: u16) -> Result<Box<dyn Remote>> {
        let stream = dial(&self.account.host, port).await?;
        let implicit = protocol == Protocol::Ftps && port == 990;
        if !implicit {
            // SSH and FTP servers both speak first, so it shows at once if this is the wrong door.
            match greeting(&stream, LOGIN).await? {
                Some(heard) if heard != (protocol == Protocol::Sftp) => return Err(Error::WrongProtocol),
                _ => {}
            }
        }
        let names = self.names.clone();
        let login = async {
            Ok(match protocol {
                Protocol::Sftp => Box::new(Sftp::open(stream, &self.account, port, self.trust.clone(), names).await?) as Box<dyn Remote>,
                Protocol::Ftps => {
                    let checker = Checker::new(&self.account.host, port, self.trust.clone(), &self.authorities);
                    Box::new(Ftp::open(stream, &self.account, port, Some(checker), names).await?)
                }
                Protocol::Ftp => Box::new(Ftp::open(stream, &self.account, port, None, names).await?),
                Protocol::Auto => unreachable!("decided before"),
            })
        };
        within(LOGIN, login).await?
    }

    /// Which protocol a given port speaks.
    async fn sniff(&self, port: u16) -> Result<Protocol> {
        if port == 990 {
            return Ok(Protocol::Ftps);
        }
        let stream = dial(&self.account.host, port).await?;
        match greeting(&stream, DIAL).await? {
            Some(true) => Ok(Protocol::Sftp),
            Some(false) => Ok(Protocol::Ftps),
            None => Err(Error::WrongProtocol),
        }
    }
}

async fn within<T>(limit: Duration, work: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(limit, work).await.map_err(|_| Error::ConnectionLost)
}

async fn dial(host: &str, port: u16) -> Result<TcpStream> {
    let addresses: Vec<_> = within(DIAL, tokio::net::lookup_host((host, port))).await.map_err(|_| Error::UnknownHost)?.map_err(|_| Error::UnknownHost)?.collect();
    // One after the other: an address that does not work is normally refused at once.
    for address in addresses {
        if let Ok(Ok(stream)) = within(DIAL, TcpStream::connect(address)).await {
            keep_line_open(&stream);
            return Ok(stream);
        }
    }
    Err(Error::Unreachable)
}

/// Looks at the first words without taking them away: `true` for SSH, `false` for FTP, `None` for anything else.
async fn greeting(stream: &TcpStream, limit: Duration) -> Result<Option<bool>> {
    let mut start = [0; 4];
    let peek = async {
        loop {
            match stream.peek(&mut start).await {
                Ok(0) | Err(_) => return Err(Error::ConnectionLost),
                Ok(n) if n < start.len() => tokio::time::sleep(Duration::from_millis(20)).await,
                Ok(_) => return Ok(()),
            }
        }
    };
    match tokio::time::timeout(limit, peek).await {
        Ok(result) => result?,
        Err(_) => return Err(Error::WrongProtocol),
    }
    Ok(match &start {
        b"SSH-" => Some(true),
        [a, b, c, b' ' | b'-'] if [a, b, c].iter().all(|d| d.is_ascii_digit()) => Some(false),
        _ => None,
    })
}
