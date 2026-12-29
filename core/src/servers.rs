use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{Error, Protocol, Result};

/// A server the user has entered. Passwords are not in here, they belong into [`crate::Secrets`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    /// Never changes, unlike everything else.
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: Option<u16>,
    pub protocol: Protocol,
    /// What was really spoken the last time, for showing it before connecting.
    pub spoken: Option<Protocol>,
    pub user: String,
    pub key_file: Option<PathBuf>,
    /// The folder to begin with. Without one, the server decides.
    pub start: Option<String>,
    pub color: usize,
    /// When it was last connected, in seconds since 1970.
    pub last: Option<i64>,
}

impl Server {
    /// The name its password goes by. With the address in it, an old password can never reach another server.
    pub fn secret(&self) -> String {
        format!("{} {} {}", self.id, if self.key_file.is_some() { "key" } else { "password" }, self.host)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Content {
    servers: Vec<Server>,
}

/// The list of servers, kept in a file.
pub struct Servers {
    file: PathBuf,
    list: Vec<Server>,
}

impl Servers {
    /// A file that cannot be read is put aside, not overwritten: it may be repairable by hand.
    pub fn load(file: impl Into<PathBuf>) -> Servers {
        let file = file.into();
        let list = match std::fs::read(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            read => match read.ok().and_then(|bytes| serde_json::from_slice::<Content>(&bytes).ok()) {
                Some(content) => content.servers,
                None => {
                    // An earlier one that was put aside is just as valuable.
                    let aside = (1..).map(|n| file.with_extension(if n == 1 { "broken".into() } else { format!("broken{n}") })).find(|p| p.symlink_metadata().is_err());
                    let _ = std::fs::rename(&file, aside.expect("some number is free"));
                    Vec::new()
                }
            },
        };
        Servers { file, list }
    }

    pub fn all(&self) -> &[Server] {
        &self.list
    }

    pub fn get(&self, id: &str) -> Option<&Server> {
        self.list.iter().find(|s| s.id == id)
    }

    pub fn new_id() -> String {
        let mut random = [0; 8];
        aws_lc_rs::rand::fill(&mut random).expect("the system has random numbers");
        format!("{:016x}", u64::from_be_bytes(random))
    }

    /// Adds a server, or replaces the one with the same id. A new one gets an id. Returns the id.
    pub fn put(&mut self, mut server: Server) -> Result<String> {
        if server.id.is_empty() {
            server.id = Servers::new_id();
        }
        let id = server.id.clone();
        match self.list.iter_mut().find(|s| s.id == id) {
            Some(old) => *old = server,
            None => self.list.push(server),
        }
        self.save()?;
        Ok(id)
    }

    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.list.retain(|s| s.id != id);
        self.save()
    }

    fn save(&self) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(&Content { servers: self.list.clone() }).expect("can always be written");
        crate::local::write_private(&self.file, &bytes).map_err(Error::local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_survives() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("deep/servers.json");
        let mut servers = Servers::load(&file);
        assert!(servers.all().is_empty());
        let a = servers.put(Server { name: "A".into(), host: "a.example".into(), port: Some(2222), protocol: Protocol::Sftp, ..Default::default() }).unwrap();
        let b = servers.put(Server { name: "B".into(), ..Default::default() }).unwrap();
        assert_ne!(a, b);
        servers.put(Server { name: "A2".into(), ..servers.get(&a).unwrap().clone() }).unwrap();
        let again = Servers::load(&file);
        assert_eq!(again.all(), servers.all());
        assert_eq!((again.all().len(), again.all()[0].name.as_str(), again.all()[0].port), (2, "A2", Some(2222)));
        servers.remove(&a).unwrap();
        assert_eq!(Servers::load(&file).all().len(), 1);
    }

    #[test]
    fn a_broken_file_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("servers.json");
        std::fs::write(&file, "{ \"servers\": [").unwrap();
        let mut servers = Servers::load(&file);
        servers.put(Server::default()).unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("servers.broken")).unwrap(), "{ \"servers\": [");
        // A second one does not replace the first.
        std::fs::write(&file, "?").unwrap();
        Servers::load(&file);
        assert_eq!(std::fs::read_to_string(dir.path().join("servers.broken")).unwrap(), "{ \"servers\": [");
        assert_eq!(std::fs::read_to_string(dir.path().join("servers.broken2")).unwrap(), "?");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_overwritten() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("servers.json");
        std::fs::write(&file, "precious").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        Servers::load(&file).put(Server::default()).unwrap();
        let aside = dir.path().join("servers.broken");
        std::fs::set_permissions(&aside, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read_to_string(aside).unwrap(), "precious");
    }

    #[test]
    fn a_file_from_another_version_can_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("servers.json");
        std::fs::write(&file, r#"{"servers":[{"id":"1","host":"x","protocol":"ftps","shiny":true}],"more":1}"#).unwrap();
        assert_eq!(Servers::load(&file).all(), [Server { id: "1".into(), host: "x".into(), protocol: Protocol::Ftps, ..Default::default() }]);
    }
}
