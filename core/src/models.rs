use std::fmt;
use std::path::PathBuf;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// SFTP first, then FTPS. Never plain FTP.
    #[default]
    Auto,
    Sftp,
    Ftps,
    /// Not encrypted. Only ever used when chosen by name.
    Ftp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder,
    /// Devices, sockets, links into nowhere: shown, but not transferred.
    Other,
}

/// One line of a listing. For a link, everything but the name describes what it points to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    /// Where it points, if this is a link. Empty when the server does not tell.
    pub link: Option<String>,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    /// Unix permissions, without the file type.
    pub mode: Option<u32>,
}

/// What is needed to log in. The caller fetches the secrets from the keyring; they are never written anywhere here.
#[derive(Clone, Default)]
pub struct Account {
    pub host: String,
    pub port: Option<u16>,
    pub protocol: Protocol,
    pub user: String,
    pub password: Option<String>,
    pub key_file: Option<PathBuf>,
    pub passphrase: Option<String>,
}

impl fmt::Debug for Account {
    // By hand, so that no log ever shows a password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account").field("host", &self.host).field("port", &self.port).field("protocol", &self.protocol).finish_non_exhaustive()
    }
}
