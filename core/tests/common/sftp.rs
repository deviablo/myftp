//! An SFTP server on russh that can be told to misbehave.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{Auth, ChannelOpenHandle, Msg, Response, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, ChannelMsg, MethodKind, MethodSet};
use russh_sftp::protocol::{Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle, SftpString, Status, StatusCode, Version};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::{PASSWORD, USER};

#[derive(Clone)]
pub struct Options {
    pub root: PathBuf,
    pub keys: Vec<PrivateKey>,
    pub allowed_key: Option<PublicKey>,
    /// Asks for the password as a question instead of taking it directly.
    pub interactive_only: bool,
    pub posix_rename: bool,
    /// The disk is full after so many bytes.
    pub room: Option<Arc<AtomicU64>>,
    /// Whether the server says why when the disk is full, or how much room is left.
    pub tells_room: bool,
    /// Files may be changed, but no new ones created.
    pub no_new_files: bool,
    pub no_renaming: bool,
    /// Which write is refused, counted from one. Happens once.
    pub fail_write: Arc<AtomicU64>,
    /// So many entries for the folder itself in every listing.
    pub dots: usize,
    /// Runs commands. Gets each one with the folders as they really are, and may change it.
    pub shell: Option<Arc<dyn Fn(String) -> String + Send + Sync>>,
    /// So many may still sign in.
    pub logins: Arc<AtomicU64>,
}

impl Options {
    pub fn new(root: PathBuf) -> Options {
        let keys = vec![new_key(Algorithm::Ed25519)];
        Options { root, keys, allowed_key: None, interactive_only: false, posix_rename: true, room: None, tells_room: true, no_new_files: false, no_renaming: false, fail_write: Arc::new(AtomicU64::new(0)), dots: 0, shell: None, logins: Arc::new(AtomicU64::new(u64::MAX)) }
    }
}

pub fn new_key(algorithm: Algorithm) -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), algorithm).unwrap()
}

pub async fn start(options: Options) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut config = russh::server::Config::default();
    config.keys = options.keys.clone();
    config.auth_rejection_time = Duration::from_millis(5);
    config.auth_rejection_time_initial = Some(Duration::ZERO);
    if options.interactive_only {
        config.methods = MethodSet::from([MethodKind::KeyboardInteractive].as_slice());
    }
    tokio::spawn(async move { Ssh { options, channels: HashMap::new() }.run_on_socket(Arc::new(config), &listener).await });
    port
}

struct Ssh {
    options: Options,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl russh::server::Server for Ssh {
    type Handler = Ssh;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Ssh {
        Ssh { options: self.options.clone(), channels: HashMap::new() }
    }
}

fn verdict(yes: bool) -> Auth {
    if yes { Auth::Accept } else { Auth::reject() }
}

impl russh::server::Handler for Ssh {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, russh::Error> {
        let room = self.options.logins.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
        Ok(verdict(room && !self.options.interactive_only && user == USER && password == PASSWORD))
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, russh::Error> {
        Ok(verdict(user == USER && self.options.allowed_key.as_ref().is_some_and(|k| k.key_data() == key.public_key.key_data())))
    }

    async fn auth_keyboard_interactive<'a>(&'a mut self, user: &str, _: &str, response: Option<Response<'a>>) -> Result<Auth, russh::Error> {
        Ok(match response {
            None => Auth::Partial { name: "".into(), instructions: "".into(), prompts: vec![("Password: ".into(), false)].into() },
            Some(mut answers) => verdict(self.options.logins.load(Ordering::SeqCst) > 0 && user == USER && answers.next().is_some_and(|a| a.as_ref() == PASSWORD.as_bytes())),
        })
    }

    async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: ChannelOpenHandle, _: &mut Session) -> Result<(), russh::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(&mut self, id: ChannelId, command: &[u8], session: &mut Session) -> Result<(), russh::Error> {
        let Some(shell) = &self.options.shell else { return session.channel_failure(id) };
        // This server shows its folder as "/", so the paths have to fit.
        let command = String::from_utf8(command.to_vec()).unwrap().replace("-C '/", &format!("-C '{}/", self.options.root.display()));
        let channel = self.channels.remove(&id).unwrap();
        session.channel_success(id)?;
        let mut child = tokio::process::Command::new("sh").arg("-c").arg(shell(command)).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let (mut read, write) = channel.split();
        tokio::spawn(async move {
            let (mut stdin, mut stderr) = (child.stdin.take(), child.stderr.take().unwrap());
            loop {
                tokio::select! {
                    m = read.wait() => match m {
                        Some(ChannelMsg::Data { data }) => if let Some(i) = &mut stdin { let _ = i.write_all(&data).await; },
                        Some(ChannelMsg::Eof) => stdin = None,
                        None | Some(ChannelMsg::Close) => return,
                        _ => {}
                    },
                    end = child.wait() => {
                        let mut words = Vec::new();
                        let _ = stderr.read_to_end(&mut words).await;
                        let _ = write.extended_data_bytes(1, words).await;
                        let _ = write.exit_status(end.unwrap().code().unwrap_or(255) as u32).await;
                        let _ = write.eof().await;
                        let _ = write.close().await;
                        return;
                    }
                }
            }
        });
        Ok(())
    }

    async fn subsystem_request(&mut self, id: ChannelId, _: &str, session: &mut Session) -> Result<(), russh::Error> {
        let channel = self.channels.remove(&id).unwrap();
        session.channel_success(id)?;
        russh_sftp::server::run(channel.into_stream(), Files { options: self.options.clone(), next: 0, open: HashMap::new() }).await;
        Ok(())
    }
}

enum Open {
    File(std::fs::File),
    Folder(Vec<File>),
}

struct Files {
    options: Options,
    next: u32,
    open: HashMap<Vec<u8>, Open>,
}

type Reply<T> = Result<T, StatusCode>;

fn code(e: std::io::Error) -> StatusCode {
    match e.kind() {
        ErrorKind::NotFound => StatusCode::NoSuchFile,
        ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn ok(id: u32) -> Status {
    Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() }
}

fn attributes(meta: &std::fs::Metadata) -> FileAttributes {
    FileAttributes { size: Some(meta.len()), permissions: Some(meta.mode()), mtime: Some(meta.mtime() as u32), atime: Some(meta.atime() as u32), ..FileAttributes::empty() }
}

impl Files {
    fn real(&self, path: &SftpString) -> PathBuf {
        let path = path.as_bytes();
        self.options.root.join(OsStr::from_bytes(path.strip_prefix(b"/").unwrap_or(path)))
    }

    fn keep(&mut self, id: u32, open: Open) -> Handle {
        self.next += 1;
        let handle = self.next.to_string();
        self.open.insert(handle.clone().into_bytes(), open);
        Handle { id, handle: SftpString::from(handle).into() }
    }

    fn file(&self, handle: &SftpHandle) -> Reply<&std::fs::File> {
        match self.open.get(handle.as_bytes()) {
            Some(Open::File(file)) => Ok(file),
            _ => Err(StatusCode::Failure),
        }
    }
}

impl russh_sftp::server::Handler for Files {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Reply<Version> {
        let mut version = Version::new();
        if self.options.posix_rename {
            version.extensions.insert("posix-rename@openssh.com".into(), "1".into());
        }
        if self.options.room.is_some() && self.options.tells_room {
            version.extensions.insert("statvfs@openssh.com".into(), "2".into());
        }
        Ok(version)
    }

    async fn open(&mut self, id: u32, path: SftpString, flags: OpenFlags, _: FileAttributes) -> Reply<Handle> {
        let real = self.real(&path);
        if flags.contains(OpenFlags::CREATE) && self.options.no_new_files && !real.exists() {
            return Err(StatusCode::PermissionDenied);
        }
        let file = std::fs::OpenOptions::from(flags).open(real).map_err(code)?;
        Ok(self.keep(id, Open::File(file)))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Reply<Status> {
        self.open.remove(handle.as_bytes());
        Ok(ok(id))
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Reply<Data> {
        let mut data = vec![0; len.min(32768) as usize];
        let n = self.file(&handle)?.read_at(&mut data, offset).map_err(code)?;
        data.truncate(n);
        if n == 0 { Err(StatusCode::Eof) } else { Ok(Data { id, data }) }
    }

    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, data: Vec<u8>) -> Reply<Status> {
        if self.options.fail_write.load(Ordering::SeqCst) > 0 && self.options.fail_write.fetch_sub(1, Ordering::SeqCst) == 1 {
            return Err(StatusCode::Failure);
        }
        if let Some(room) = &self.options.room {
            if room.try_update(Ordering::SeqCst, Ordering::SeqCst, |r| r.checked_sub(data.len() as u64)).is_err() {
                room.store(0, Ordering::SeqCst);
                return Err(StatusCode::Failure);
            }
        }
        self.file(&handle)?.write_all_at(&data, offset).map_err(code)?;
        Ok(ok(id))
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Reply<Attrs> {
        Ok(Attrs { id, attrs: attributes(&std::fs::symlink_metadata(self.real(&path)).map_err(code)?) })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Reply<Attrs> {
        Ok(Attrs { id, attrs: attributes(&std::fs::metadata(self.real(&path)).map_err(code)?) })
    }

    async fn setstat(&mut self, id: u32, path: SftpString, attrs: FileAttributes) -> Reply<Status> {
        if let Some(mode) = attrs.permissions {
            std::fs::set_permissions(self.real(&path), std::fs::Permissions::from_mode(mode)).map_err(code)?;
        }
        if let Some(at) = attrs.mtime {
            let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(at.into());
            std::fs::File::options().write(true).open(self.real(&path)).and_then(|f| f.set_modified(at)).map_err(code)?;
        }
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Reply<Handle> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(self.real(&path)).map_err(code)? {
            let entry = entry.map_err(code)?;
            files.push(File::new(entry.file_name().into_vec(), attributes(&entry.metadata().map_err(code)?)));
        }
        files.extend((0..self.options.dots).map(|_| File::new(".", FileAttributes::empty())));
        // What a malicious server would try.
        files.push(File::new("../outside", FileAttributes::empty()));
        Ok(self.keep(id, Open::Folder(files)))
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Reply<Name> {
        match self.open.get_mut(handle.as_bytes()) {
            Some(Open::Folder(files)) if !files.is_empty() => {
                let n = files.len().min(3000);
                Ok(Name { id, files: files.drain(..n).collect() })
            }
            _ => Err(StatusCode::Eof),
        }
    }

    async fn remove(&mut self, id: u32, path: SftpString) -> Reply<Status> {
        std::fs::remove_file(self.real(&path)).map_err(code)?;
        Ok(ok(id))
    }

    async fn mkdir(&mut self, id: u32, path: SftpString, _: FileAttributes) -> Reply<Status> {
        std::fs::create_dir(self.real(&path)).map_err(code)?;
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Reply<Status> {
        std::fs::remove_dir(self.real(&path)).map_err(code)?;
        Ok(ok(id))
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Reply<Name> {
        let full = match path.as_bytes() {
            b"." | b"" => b"/".to_vec(),
            _ => {
                let real = std::fs::canonicalize(self.real(&path)).map_err(code)?;
                let root = std::fs::canonicalize(&self.options.root).map_err(code)?;
                [b"/", real.strip_prefix(root).map_err(|_| StatusCode::PermissionDenied)?.as_os_str().as_bytes()].concat()
            }
        };
        Ok(Name { id, files: vec![File::dummy(full)] })
    }

    async fn readlink(&mut self, id: u32, path: SftpString) -> Reply<Name> {
        let target = std::fs::read_link(self.real(&path)).map_err(code)?;
        Ok(Name { id, files: vec![File::dummy(target.into_os_string().into_vec())] })
    }

    /// As the standard wants it: never over something else.
    async fn rename(&mut self, id: u32, from: SftpString, to: SftpString) -> Reply<Status> {
        if self.options.no_renaming {
            return Err(StatusCode::PermissionDenied);
        }
        if std::fs::symlink_metadata(self.real(&to)).is_ok() {
            return Err(StatusCode::Failure);
        }
        std::fs::rename(self.real(&from), self.real(&to)).map_err(code)?;
        Ok(ok(id))
    }

    async fn extended(&mut self, id: u32, request: String, data: Vec<u8>) -> Reply<Packet> {
        let field = |at: usize| -> Option<(SftpString, usize)> {
            let len = u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize;
            Some((data.get(at + 4..at + 4 + len)?.to_vec().into(), at + 4 + len))
        };
        match request.as_str() {
            "posix-rename@openssh.com" if self.options.posix_rename => {
                if self.options.no_renaming {
                    return Err(StatusCode::PermissionDenied);
                }
                let (from, at) = field(0).ok_or(StatusCode::BadMessage)?;
                let (to, _) = field(at).ok_or(StatusCode::BadMessage)?;
                std::fs::rename(self.real(&from), self.real(&to)).map_err(code)?;
                Ok(ok(id).into())
            }
            "statvfs@openssh.com" => {
                let free = self.options.room.as_ref().map_or(1000, |r| r.load(Ordering::SeqCst) / 4096);
                let numbers = [4096, 4096, 1000, free, free, 1000, 500, 500, 1, 0, 255u64];
                Ok(Packet::ExtendedReply(russh_sftp::protocol::ExtendedReply { id, data: numbers.iter().flat_map(|n| n.to_be_bytes()).collect() }))
            }
            _ => Err(StatusCode::OpUnsupported),
        }
    }
}
