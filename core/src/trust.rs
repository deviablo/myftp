//! Which servers were accepted by hand: SFTP keys and FTPS certificates that no authority vouches for.
//!
//! One line each: `host port key ssh-ed25519 AAAA…` or `host port cert <sha256>`.

use std::path::PathBuf;
use std::sync::Mutex;

use russh::keys::{Algorithm, PublicKey};

use crate::{Error, Result};

pub struct Trust {
    file: PathBuf,
    /// Keys that ssh in the terminal already knows. Only ever read.
    ssh: Option<PathBuf>,
    // The file is read again each time, so two connections must not rewrite it at once.
    writing: Mutex<()>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Known,
    Unknown,
    Changed,
}

struct Line {
    host: String,
    port: u16,
    kind: String,
    value: String,
}

impl Trust {
    pub fn new(file: impl Into<PathBuf>) -> Trust {
        Trust { file: file.into(), ssh: None, writing: Mutex::new(()) }
    }

    /// Also accepts what is in this `known_hosts` file, usually `~/.ssh/known_hosts`.
    pub fn with_ssh_file(mut self, file: impl Into<PathBuf>) -> Trust {
        self.ssh = Some(file.into());
        self
    }

    /// Accepts the key from [`Error::UnknownKey`], after the user has said yes. Replaces an older one.
    pub fn accept_key(&self, host: &str, port: u16, key: &str) -> Result<()> {
        let key = PublicKey::from_openssh(key).map_err(|e| Error::BadKeyFile(e.to_string()))?;
        self.store(host, port, "key", &plain(&key)?)
    }

    /// Accepts the certificate from [`Error::UntrustedCertificate`], after the user has said yes.
    pub fn accept_certificate(&self, host: &str, port: u16, fingerprint: &str) -> Result<()> {
        self.store(host, port, "cert", fingerprint)
    }

    /// Forgets a server, for when it is removed from the app.
    pub fn forget(&self, host: &str, port: u16) -> Result<()> {
        let _guard = self.writing.lock().unwrap();
        let mut lines = self.load()?;
        lines.retain(|l| !(l.host == host && l.port == port));
        self.save(&lines)
    }

    pub(crate) fn check_key(&self, host: &str, port: u16, key: &PublicKey) -> Result<Verdict> {
        let known = self.keys(host, port)?;
        Ok(if known.good.iter().any(|k| k.key_data() == key.key_data()) {
            Verdict::Known
        } else if known.good.is_empty() && !known.other {
            Verdict::Unknown
        } else {
            // Also when only another kind of key is known: "a new kind of key" is what an attacker would say.
            Verdict::Changed
        })
    }

    /// Ask the server for a key of these kinds, or a perfectly good server would seem to have changed.
    pub(crate) fn known_algorithms(&self, host: &str, port: u16) -> Result<Vec<Algorithm>> {
        Ok(self.keys(host, port)?.good.iter().map(PublicKey::algorithm).collect())
    }

    pub(crate) fn check_certificate(&self, host: &str, port: u16, fingerprint: &str) -> Result<Verdict> {
        let known = self.load()?.into_iter().find(|l| l.host == host && l.port == port && l.kind == "cert");
        Ok(match known {
            None => Verdict::Unknown,
            Some(l) if l.value == fingerprint => Verdict::Known,
            Some(_) => Verdict::Changed,
        })
    }

    /// Our own word counts more than the file of ssh, which may be out of date.
    fn keys(&self, host: &str, port: u16) -> Result<Keys> {
        let mut keys = Vec::new();
        for line in self.load()?.iter().filter(|l| l.host == host && l.port == port && l.kind == "key") {
            keys.push(PublicKey::from_openssh(&line.value).map_err(|_| self.damaged())?);
        }
        if let (true, Some(ssh)) = (keys.is_empty(), &self.ssh) {
            return Ok(ssh_keys(&std::fs::read(ssh).unwrap_or_default(), host, port));
        }
        Ok(Keys { good: keys, other: false })
    }

    /// Whether what we know about its key comes from ssh only, so that removing the server here changes nothing.
    pub fn is_known_to_ssh_only(&self, host: &str, port: u16) -> bool {
        self.load().is_ok_and(|l| !l.iter().any(|l| l.host == host && l.port == port && l.kind == "key")) && self.keys(host, port).is_ok_and(|k| k.other || !k.good.is_empty())
    }

    /// A file that is there but cannot be read is an error: "unknown" would let a changed key pass as a new server.
    fn load(&self) -> Result<Vec<Line>> {
        let text = match std::fs::read_to_string(&self.file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::local(e)),
        };
        let read = |line: &str| {
            let mut parts = line.splitn(4, ' ');
            Some(Line { host: parts.next()?.into(), port: parts.next()?.parse().ok()?, kind: parts.next()?.into(), value: parts.next()?.into() })
        };
        text.lines().filter(|l| !l.is_empty()).map(|l| read(l).ok_or_else(|| self.damaged())).collect()
    }

    fn damaged(&self) -> Error {
        Error::Local(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{} is damaged", self.file.display())))
    }

    fn store(&self, host: &str, port: u16, kind: &str, value: &str) -> Result<()> {
        let _guard = self.writing.lock().unwrap();
        let mut lines = self.load()?;
        lines.retain(|l| !(l.host == host && l.port == port && l.kind == kind));
        lines.push(Line { host: host.into(), port, kind: kind.into(), value: value.into() });
        self.save(&lines)
    }

    fn save(&self, lines: &[Line]) -> Result<()> {
        let text: String = lines.iter().map(|l| format!("{} {} {} {}\n", l.host, l.port, l.kind, l.value)).collect();
        crate::local::write_private(&self.file, text.as_bytes()).map_err(Error::local)
    }
}

struct Keys {
    good: Vec<PublicKey>,
    /// There is one that we cannot read or that was withdrawn. Then the server is not a new one.
    other: bool,
}

/// What a `known_hosts` file says about a server.
fn ssh_keys(text: &[u8], host: &str, port: u16) -> Keys {
    let host = if port == 22 { host.to_string() } else { format!("[{host}]:{port}") };
    let (mut keys, mut revoked) = (Keys { good: Vec::new(), other: false }, Vec::new());
    for line in String::from_utf8_lossy(text).lines() {
        let mut words = line.split_ascii_whitespace().peekable();
        let mark = words.next_if(|w| w.starts_with('@'));
        let Some(hosts) = words.next().filter(|h| !h.starts_with('#')) else { continue };
        // Authorities for whole groups of servers are nothing we could check.
        if mark == Some("@cert-authority") || !hosts.split(',').any(|h| is_host(&host, h)) {
            continue;
        }
        let key = PublicKey::from_openssh(&words.take(2).collect::<Vec<_>>().join(" "));
        match (key, mark) {
            (Ok(key), None) => keys.good.push(key),
            (Ok(key), Some(_)) => {
                keys.other = true;
                revoked.push(key);
            }
            (Err(_), _) => keys.other = true,
        }
    }
    keys.good.retain(|k| !revoked.iter().any(|r| r.key_data() == k.key_data()));
    keys
}

/// `example.org`, or hidden as `|1|salt|hash`.
fn is_host(host: &str, entry: &str) -> bool {
    use aws_lc_rs::hmac;
    use base64::{prelude::BASE64_STANDARD, Engine};
    let Some(hidden) = entry.strip_prefix("|1|") else { return host == entry };
    let Some((Ok(salt), Ok(hash))) = hidden.split_once('|').map(|(s, h)| (BASE64_STANDARD.decode(s), BASE64_STANDARD.decode(h))) else { return false };
    hmac::verify(&hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &salt), host.as_bytes(), &hash).is_ok()
}

/// The key without its comment, which is only somebody's e-mail address.
pub(crate) fn plain(key: &PublicKey) -> Result<String> {
    PublicKey::from(key.key_data().clone()).to_openssh().map_err(|e| Error::BadKeyFile(e.to_string()))
}
