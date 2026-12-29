use std::io;

pub type Result<T> = std::result::Result<T, Error>;

/// Where something went wrong: people need to know whose disk is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Computer,
    Server,
}

/// Everything that can go wrong. The app picks its wording by variant; the texts here are for logs.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("there is no server with this name")]
    UnknownHost,
    #[error("the server does not answer")]
    Unreachable,
    #[error("the connection was lost")]
    ConnectionLost,
    #[error("there is no such server at this port")]
    WrongProtocol,
    #[error("wrong user name or password")]
    LoginFailed,
    #[error("the key file needs a passphrase")]
    KeyNeedsPassphrase,
    #[error("the key file cannot be used: {0}")]
    BadKeyFile(String),
    /// First contact over SFTP. Ask, then `Trust::accept_key` and connect again.
    #[error("unknown server key {fingerprint}")]
    UnknownKey { host: String, port: u16, key: String, fingerprint: String },
    /// Never offer to simply continue here: this is what an attack looks like.
    #[error("the server key has changed to {fingerprint}")]
    KeyChanged { host: String, port: u16, key: String, fingerprint: String },
    /// `changed` means that another certificate was accepted by hand before.
    #[error("the certificate cannot be trusted: {reason}")]
    UntrustedCertificate { host: String, port: u16, fingerprint: String, reason: CertificateProblem, changed: bool },
    #[error("the encrypted connection failed: {0}")]
    Encryption(String),
    #[error("the server offers no encryption")]
    NoEncryption,
    #[error("not found")]
    NotFound,
    #[error("permission denied")]
    PermissionDenied,
    #[error("there already is something with this name")]
    Exists,
    #[error("no space left ({0:?})")]
    DiskFull(Side),
    #[error("this name cannot be used")]
    BadName,
    #[error("the server cannot do this")]
    Unsupported,
    #[error("this is not a file")]
    NotAFile,
    #[error("arrived incomplete: {actual} of {expected} bytes")]
    Incomplete { expected: u64, actual: u64 },
    /// Somebody else has changed an open file on the server.
    #[error("the file on the server has changed")]
    ChangedOnServer,
    #[error("the file changed during the transfer")]
    SourceChanged,
    /// The new file could not take its place, and the old one is still under this name on the server.
    #[error("{cause}; the old file is now called {path}")]
    LeftAside { path: String, cause: Box<Error> },
    /// The server only allowed writing straight into the file, and that did not get to its end.
    #[error("{cause}; the file on the server is incomplete now")]
    LeftTorn { cause: Box<Error> },
    #[error("cancelled")]
    Cancelled,
    #[error("on this computer: {0}")]
    Local(io::Error),
    #[error("the server says: {0}")]
    Server(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CertificateProblem {
    #[error("expired")]
    Expired,
    #[error("issued for another server")]
    WrongName,
    #[error("issued by an unknown authority")]
    UnknownIssuer,
    #[error("{0}")]
    Other(String),
}

impl Error {
    /// Worth another try with a fresh connection.
    pub fn is_transient(&self) -> bool {
        matches!(self, Error::UnknownHost | Error::Unreachable | Error::ConnectionLost)
    }

    /// There is no connection, so everything else that needs one would fail the same way.
    pub fn is_about_connection(&self) -> bool {
        use Error::*;
        if let LeftAside { cause, .. } | LeftTorn { cause } = self {
            return cause.is_about_connection();
        }
        self.is_transient() || matches!(self, WrongProtocol | LoginFailed | KeyNeedsPassphrase | BadKeyFile(_) | UnknownKey { .. } | KeyChanged { .. } | UntrustedCertificate { .. } | Encryption(_) | NoEncryption)
    }

    /// The server is there and said no to this one request.
    pub(crate) fn is_refusal(&self) -> bool {
        matches!(self, Error::PermissionDenied | Error::Unsupported | Error::BadName | Error::NotFound | Error::Server(_))
    }

    /// It said no because this is not allowed or not known, and not because something went wrong.
    pub(crate) fn is_forbidden(&self) -> bool {
        matches!(self, Error::PermissionDenied | Error::Unsupported | Error::BadName)
    }

    pub(crate) fn local(e: io::Error) -> Error {
        match e.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Error::DiskFull(Side::Computer),
            io::ErrorKind::AlreadyExists => Error::Exists,
            _ => Error::Local(e),
        }
    }

    /// Servers put the reason into free text, mostly the English messages of the C library.
    pub(crate) fn from_text(text: &str) -> Error {
        let low = text.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| low.contains(w));
        if has(&["no space", "disk full", "quota", "insufficient storage", "out of space"]) {
            Error::DiskFull(Side::Server)
        } else if has(&["already exist", "file exists"]) {
            Error::Exists
        } else if has(&["permission", "denied", "not permitted", "not allowed", "read-only"]) {
            Error::PermissionDenied
        } else if has(&["no such file", "no such dir", "not found", "does not exist", "doesn't exist", "cannot find"]) {
            Error::NotFound
        } else {
            Error::Server(text.trim().to_string())
        }
    }
}
