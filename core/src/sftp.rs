use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::{Algorithm, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, ChannelWriteHalf, MethodKind};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::rawsession::Limits;
use russh_sftp::client::RawSftpSession;
use russh_sftp::extensions;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpHandle, SftpString, StatusCode};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

use crate::names::{from_latin1, Names};
use crate::path::{self, check};
use crate::pipe::{Reader, Writer};
use crate::progress::{pump, Fault, STALLED};
use crate::trust::{plain, Trust, Verdict};
use crate::{Account, Entry, Error, Kind, Move, Progress, Protocol, Remote, Result, Side};

pub(crate) struct Sftp {
    ssh: Handle<Guard>,
    sftp: Arc<RawSftpSession>,
    limits: Limits,
    /// Can put a file in the place of another in one step.
    replaces: bool,
    /// Tells how much space is left.
    tells_space: bool,
    names: Names,
    /// The server need not work in order, so only what it has confirmed counts.
    sure: u64,
}

/// Decides about the key of the server before anything secret is sent.
struct Guard {
    host: String,
    port: u16,
    trust: Arc<Trust>,
    reason: Arc<Mutex<Option<Error>>>,
}

impl Guard {
    fn judge(&self, key: &PublicKeyOrCertificate) -> Result<()> {
        let key = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            // Not asked for, so not expected. We know no authorities for them.
            PublicKeyOrCertificate::Certificate(_) => return Err(Error::Encryption("unexpected host certificate".into())),
        };
        let (host, port, fingerprint) = (self.host.clone(), self.port, key.fingerprint(HashAlg::Sha256).to_string());
        match self.trust.check_key(&self.host, self.port, &key)? {
            Verdict::Known => Ok(()),
            Verdict::Unknown => Err(Error::UnknownKey { host, port, key: plain(&key)?, fingerprint }),
            Verdict::Changed => Err(Error::KeyChanged { host, port, key: plain(&key)?, fingerprint }),
        }
    }
}

impl client::Handler for Guard {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> std::result::Result<bool, Self::Error> {
        match self.judge(key) {
            Ok(()) => Ok(true),
            Err(e) => {
                *self.reason.lock().unwrap() = Some(e);
                Ok(false)
            }
        }
    }
}

impl Sftp {
    pub async fn open(stream: TcpStream, account: &Account, port: u16, trust: Arc<Trust>, names: Names) -> Result<Sftp> {
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(20));
        config.nodelay = true;
        // The kinds of key we know this server by come first.
        let known = trust.known_algorithms(&account.host, port)?;
        let is_known = |a: &Algorithm| known.iter().any(|k| k == a || (matches!(k, Algorithm::Rsa { .. }) && matches!(a, Algorithm::Rsa { .. })));
        // Signatures with SHA-1 can be forged by now.
        let (mut first, rest): (Vec<_>, Vec<_>) = config.preferred.key.iter().filter(|a| !matches!(a, Algorithm::Rsa { hash: None })).cloned().partition(is_known);
        first.extend(rest);
        config.preferred.key = first.into();

        let reason = Arc::new(Mutex::new(None));
        let guard = Guard { host: account.host.clone(), port, trust, reason: reason.clone() };
        let mut ssh = match client::connect_stream(Arc::new(config), stream, guard).await {
            Ok(ssh) => ssh,
            Err(e) => return Err(reason.lock().unwrap().take().unwrap_or_else(|| ssh_error(e))),
        };
        login(&mut ssh, account).await?;
        let channel = ssh.channel_open_session().await.map_err(ssh_error)?;
        // Logged in, but no files: an account for the terminal only.
        channel.request_subsystem(true, "sftp").await.map_err(ssh_error)?;
        // Slow disks may take a while to answer.
        let config = russh_sftp::client::Config { request_timeout_secs: 30, ..Default::default() };
        let mut sftp = RawSftpSession::new_with_config(channel.into_stream(), config);
        let version = sftp.init().await.map_err(|_| Error::Unsupported)?;
        let has = |name: &str, number: &str| version.extensions.get(name).is_some_and(|v| v == number);
        let limits = if has(extensions::LIMITS, "1") { Limits::from(sftp.limits().await.map_err(map)?) } else { Limits::default() };
        sftp.set_limits(limits);
        Ok(Sftp { ssh, sftp: Arc::new(sftp), limits, replaces: has(extensions::POSIX_RENAME, "1"), tells_space: has(extensions::STATVFS, "2"), names, sure: 0 })
    }

    fn raw(&self, path: &str) -> Result<SftpString> {
        check(path)?;
        Ok(self.names.to_bytes(path).into())
    }

    /// The protocol has a single word, "Failure", for nearly everything. This finds out more.
    async fn explain(&self, error: SftpError, path: &str) -> Error {
        let error = map(error);
        let Error::Server(_) = error else { return error };
        if !self.tells_space {
            return error;
        }
        match self.sftp.statvfs(self.names.to_bytes(path::parent(path))).await {
            Ok(fs) if fs.blocks > 0 && fs.blocks_avail == 0 => Error::DiskFull(Side::Server),
            _ => error,
        }
    }

    /// For failed creating and renaming: is there something in the way?
    async fn blocked(&self, error: SftpError, path: &str) -> Error {
        if self.sftp.lstat(self.names.to_bytes(path)).await.is_ok() {
            return Error::Exists;
        }
        self.explain(error, path).await
    }

    /// A failed read or write only comes back as text. Whether the line is still up, we have to try.
    async fn fault(&self, fault: Fault, writing: bool, path: &str) -> Error {
        let e = match (fault, writing) {
            (Fault::Cancelled, _) => return Error::Cancelled,
            (Fault::Read(e), true) | (Fault::Write(e), false) => return Error::local(e),
            (Fault::Read(e), false) | (Fault::Write(e), true) => e,
        };
        if self.ssh.is_closed() || e.kind() == std::io::ErrorKind::TimedOut || self.sftp.realpath(".").await.is_err() {
            return Error::ConnectionLost;
        }
        match Error::from_text(&e.to_string()) {
            Error::Server(text) => self.explain(failure(text), path).await,
            known => known,
        }
    }

    /// Follows a link for the listing.
    async fn follow(&self, path: SftpString, mut entry: Entry) -> Entry {
        if let Some(target) = self.sftp.readlink(path.clone()).await.ok().and_then(|n| n.files.into_iter().next()) {
            let target = target.filename.as_bytes();
            entry.link = Some(String::from_utf8(target.to_vec()).unwrap_or_else(|_| from_latin1(target)));
        }
        match self.sftp.stat(path).await {
            Ok(meta) => describe(entry.name, &meta.attrs, entry.link),
            Err(_) => Entry { kind: Kind::Other, size: None, ..entry },
        }
    }

    /// The whole path of something, without links.
    async fn real(&self, path: impl Into<SftpString>) -> Result<Option<String>> {
        let name = self.sftp.realpath(path).await.map_err(map)?.files.into_iter().next();
        // If that is not UTF-8 we could not ask for it again.
        Ok(name.and_then(|n| String::from_utf8(n.filename.as_bytes().to_vec()).ok()).filter(|p| p.starts_with('/')))
    }

    async fn read_folder(&self, handle: &SftpHandle) -> Result<Vec<(Vec<u8>, FileAttributes)>> {
        let mut found = Vec::new();
        let mut length = 0;
        loop {
            let seen = found.len();
            match self.sftp.readdir(handle.clone()).await {
                Ok(name) => found.extend(name.files.into_iter().map(|f| (f.filename.as_bytes().to_vec(), f.attrs)).filter(|(n, _)| n != b"." && n != b"..")),
                Err(SftpError::Status(s)) if s.status_code == StatusCode::Eof => return Ok(found),
                Err(e) => return Err(map(e)),
            }
            length += found[seen..].iter().map(|(n, _): &(Vec<u8>, _)| n.len()).sum::<usize>();
            // By number, and by length: a single name can be as long as a whole answer.
            if found.len() > MANY || length > LONG {
                return Err(Error::Server("the folder never ends".into()));
            }
        }
    }

    async fn move_one(&self, m: &Move) -> Result<()> {
        let (from, to) = (self.raw(&m.from)?, self.raw(&m.to)?);
        let old = match self.sftp.lstat(to.clone()).await.map_err(map) {
            Err(Error::NotFound) => {
                return match self.sftp.rename(from, to).await {
                    Ok(_) => Ok(()),
                    Err(e) => Err(self.blocked(e, &m.to).await),
                };
            }
            Err(e) => return Err(e),
            Ok(old) => old.attrs,
        };
        if !m.overwrite || !self.replaces || !old.is_regular() {
            return Err(Error::Exists);
        }
        let mode = FileAttributes { permissions: old.permissions.map(|p| p & 0o7777), ..FileAttributes::empty() };
        self.sftp.setstat(from.clone(), mode).await.map_err(map)?;
        self.sftp.posix_rename(from, to).await.map(drop).map_err(map)
    }

    /// Closes a file or folder. The server may also report here that something could not be written.
    async fn close_handle(&self, handle: SftpHandle) -> std::result::Result<(), SftpError> {
        self.sftp.close(handle).await.map(drop)
    }
}

/// A command on the server. It must not be left behind waiting when nobody is interested any more.
struct Command(Option<ChannelWriteHalf<client::Msg>>);

impl Drop for Command {
    fn drop(&mut self) {
        if let (Some(channel), Ok(runtime)) = (self.0.take(), tokio::runtime::Handle::try_current()) {
            runtime.spawn(async move { channel.close().await });
        }
    }
}

/// For the shell of the server: between these marks nothing has a meaning but the mark itself.
fn quoted(text: &[u8]) -> Vec<u8> {
    let mut out = vec![b'\''];
    for b in text {
        if *b == b'\'' { out.extend(b"'\\''") } else { out.push(*b) }
    }
    out.push(b'\'');
    out
}

fn failure(text: String) -> SftpError {
    SftpError::Status(russh_sftp::protocol::Status { id: 0, status_code: StatusCode::Failure, error_message: text, language_tag: String::new() })
}

/// First the key file, then the password: some servers want both.
async fn login(ssh: &mut Handle<Guard>, account: &Account) -> Result<()> {
    if let Some(file) = &account.key_file {
        let (file, passphrase) = (file.clone(), account.passphrase.clone());
        // Unlocking a key is slow on purpose.
        let key = tokio::task::spawn_blocking(move || russh::keys::load_secret_key(file, passphrase.as_deref())).await.map_err(|e| Error::BadKeyFile(e.to_string()))?;
        let key = key.map_err(|e| match e {
            russh::keys::Error::KeyIsEncrypted => Error::KeyNeedsPassphrase,
            // A wrong passphrase turns up as nonsense after decrypting.
            _ if account.passphrase.is_some() => Error::KeyNeedsPassphrase,
            e => Error::BadKeyFile(e.to_string()),
        })?;
        let hash = ssh.best_supported_rsa_hash().await.map_err(ssh_error)?.unwrap_or(Some(HashAlg::Sha256));
        if ssh.authenticate_publickey(&account.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await.map_err(ssh_error)?.success() {
            return Ok(());
        }
    }
    let Some(password) = &account.password else {
        // Somebody may really have an account without any password.
        let open = account.key_file.is_none() && ssh.authenticate_none(&account.user).await.map_err(ssh_error)?.success();
        return if open { Ok(()) } else { Err(Error::LoginFailed) };
    };
    match ssh.authenticate_password(&account.user, password).await.map_err(ssh_error)? {
        AuthResult::Success => return Ok(()),
        AuthResult::Failure { remaining_methods, .. } if remaining_methods.contains(&MethodKind::KeyboardInteractive) => {}
        AuthResult::Failure { .. } => return Err(Error::LoginFailed),
    }
    // The same password, but asked for as a question.
    let mut answer = ssh.authenticate_keyboard_interactive_start(&account.user, None).await.map_err(ssh_error)?;
    for _ in 0..5 {
        match answer {
            KeyboardInteractiveAuthResponse::Success => return Ok(()),
            KeyboardInteractiveAuthResponse::Failure { .. } => break,
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                // One hidden question is the password. More than that is a second factor we cannot answer.
                if prompts.len() > 1 || prompts.iter().any(|p| p.echo) {
                    break;
                }
                let answers = prompts.iter().map(|_| password.clone()).collect();
                answer = ssh.authenticate_keyboard_interactive_respond(answers).await.map_err(ssh_error)?;
            }
        }
    }
    Err(Error::LoginFailed)
}

fn ssh_error(e: russh::Error) -> Error {
    match e {
        russh::Error::NoCommonAlgo { .. } => Error::Encryption(e.to_string()),
        russh::Error::RequestDenied | russh::Error::ChannelOpenFailure(_) => Error::Unsupported,
        _ => Error::ConnectionLost,
    }
}

fn map(e: SftpError) -> Error {
    match e {
        SftpError::Status(s) => match s.status_code {
            StatusCode::NoSuchFile => Error::NotFound,
            StatusCode::PermissionDenied => Error::PermissionDenied,
            StatusCode::OpUnsupported => Error::Unsupported,
            StatusCode::NoConnection | StatusCode::ConnectionLost => Error::ConnectionLost,
            _ => Error::from_text(&s.error_message),
        },
        SftpError::Limited(text) => Error::Server(text),
        SftpError::IO(_) | SftpError::Timeout | SftpError::UnexpectedPacket | SftpError::UnexpectedBehavior(_) => Error::ConnectionLost,
    }
}

fn describe(name: String, meta: &FileAttributes, link: Option<String>) -> Entry {
    let kind = match meta.permissions {
        // Without a type, such as from very plain servers, a file is the best guess.
        None => Kind::File,
        Some(p) if p & 0o170000 == 0 => Kind::File,
        Some(_) if meta.is_dir() => Kind::Folder,
        Some(_) if meta.is_regular() => Kind::File,
        Some(_) => Kind::Other,
    };
    Entry {
        name,
        kind,
        link,
        size: meta.size.filter(|_| kind == Kind::File),
        modified: meta.mtime.map(|t| UNIX_EPOCH + Duration::from_secs(t.into())),
        mode: meta.permissions.map(|p| p & 0o7777),
    }
}

/// Runs a few at a time: one by one is slow far away, all at once is more than some servers bear.
async fn some_at_a_time<T>(jobs: Vec<impl Future<Output = T>>) -> Vec<T> {
    let mut out = Vec::with_capacity(jobs.len());
    let mut jobs = jobs.into_iter().peekable();
    while jobs.peek().is_some() {
        out.extend(futures_util::future::join_all(jobs.by_ref().take(32)).await);
    }
    out
}

/// More than any real folder has. A malicious server could go on until the memory is full.
pub(crate) const MANY: usize = 1_000_000;
/// All names of a folder together, in bytes.
const LONG: usize = 64 * 1024 * 1024;
pub(crate) const LISTING: Duration = Duration::from_secs(180);

#[async_trait]
impl Remote for Sftp {
    fn protocol(&self) -> Protocol {
        Protocol::Sftp
    }

    async fn home(&mut self) -> Result<String> {
        Ok(self.real(".").await?.unwrap_or_else(|| "/".into()))
    }

    async fn list(&mut self, folder: &str) -> Result<Vec<Entry>> {
        let handle = self.sftp.opendir(self.raw(folder)?).await.map_err(map)?.handle;
        let found = tokio::time::timeout(LISTING, self.read_folder(&handle)).await.unwrap_or(Err(Error::ConnectionLost));
        if !matches!(found, Err(Error::ConnectionLost)) {
            let _ = self.close_handle(handle).await;
        }
        let (raw, metas): (Vec<_>, Vec<_>) = found?.into_iter().unzip();
        let mut entries = Vec::new();
        let mut links = Vec::new();
        for (name, meta) in self.names.learn_all(folder, raw).into_iter().zip(metas) {
            if !path::is_safe_name(&name) {
                continue;
            }
            if meta.is_symlink() {
                let entry = describe(name, &meta, Some(String::new()));
                links.push(self.follow(self.names.to_bytes(&path::join(folder, &entry.name)).into(), entry));
            } else {
                entries.push(describe(name, &meta, None));
            }
        }
        let links = some_at_a_time(links).await;
        entries.extend(links);
        Ok(entries)
    }

    async fn stat(&mut self, path: &str) -> Result<Entry> {
        let raw = self.raw(path)?;
        let meta = self.sftp.lstat(raw.clone()).await.map_err(map)?.attrs;
        let name = path::name(path).to_string();
        Ok(if meta.is_symlink() { self.follow(raw, describe(name, &meta, Some(String::new()))).await } else { describe(name, &meta, None) })
    }

    async fn size(&mut self, path: &str) -> Result<Option<u64>> {
        Ok(self.sftp.stat(self.raw(path)?).await.map_err(map)?.attrs.size)
    }

    async fn resolve(&mut self, path: &str) -> Result<Option<String>> {
        Ok(self.real(self.raw(path)?).await?.filter(|t| t != path))
    }

    async fn create_folder(&mut self, path: &str) -> Result<()> {
        match self.sftp.mkdir(self.raw(path)?, FileAttributes::empty()).await {
            Ok(_) => Ok(()),
            Err(e) => Err(self.blocked(e, path).await),
        }
    }

    async fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let (from, raw) = (self.raw(from)?, self.raw(to)?);
        // The standard says that renaming never replaces anything, but not every server cares.
        match self.sftp.lstat(raw.clone()).await.map_err(map) {
            Ok(_) => return Err(Error::Exists),
            Err(Error::NotFound) => {}
            Err(e) => return Err(e),
        }
        match self.sftp.rename(from, raw).await {
            Ok(_) => Ok(()),
            Err(e) => Err(self.blocked(e, to).await),
        }
    }

    async fn replace(&mut self, from: &str, to: &str) -> Result<()> {
        let (from, raw) = (self.raw(from)?, self.raw(to)?);
        if !self.replaces {
            return self.sftp.rename(from, raw).await.map(drop).map_err(map);
        }
        match self.sftp.posix_rename(from, raw).await {
            Ok(_) => Ok(()),
            Err(e) => Err(self.explain(e, to).await),
        }
    }

    async fn remove_file(&mut self, path: &str) -> Result<()> {
        self.sftp.remove(self.raw(path)?).await.map(drop).map_err(map)
    }

    async fn remove_files(&mut self, paths: &[String]) -> Vec<Result<()>> {
        let me = &*self;
        some_at_a_time(paths.iter().map(|p| async move { me.sftp.remove(me.raw(p)?).await.map(drop).map_err(map) }).collect()).await
    }

    async fn remove_folder(&mut self, path: &str) -> Result<()> {
        self.sftp.rmdir(self.raw(path)?).await.map(drop).map_err(map)
    }

    async fn set_mode(&mut self, path: &str, mode: u32) -> Result<()> {
        let meta = FileAttributes { permissions: Some(mode & 0o7777), ..FileAttributes::empty() };
        self.sftp.setstat(self.raw(path)?, meta).await.map(drop).map_err(map)
    }

    async fn set_modified(&mut self, path: &str, at: SystemTime) -> Result<()> {
        // The protocol only knows both together.
        let at = at.duration_since(UNIX_EPOCH).ok().and_then(|d| u32::try_from(d.as_secs()).ok()).ok_or(Error::Unsupported)?;
        let meta = FileAttributes { atime: Some(at), mtime: Some(at), ..FileAttributes::empty() };
        self.sftp.setstat(self.raw(path)?, meta).await.map(drop).map_err(map)
    }

    async fn read(&mut self, path: &str, offset: u64, to: &mut (dyn AsyncWrite + Send + Unpin), progress: &Progress) -> Result<()> {
        let handle = self.sftp.open(self.raw(path)?, OpenFlags::READ, FileAttributes::empty()).await.map_err(map)?.handle;
        let mut file = Reader::new(self.sftp.clone(), handle.clone(), offset, self.limits.read_len);
        let result = pump(&mut file, to, offset, progress).await;
        drop(file);
        let result = match result {
            Ok(_) => Ok(()),
            Err(fault) => Err(self.fault(fault, false, path).await),
        };
        if !matches!(result, Err(Error::ConnectionLost)) {
            let _ = self.close_handle(handle).await;
        }
        result
    }

    async fn write(&mut self, path: &str, offset: u64, from: &mut (dyn AsyncRead + Send + Unpin), progress: &Progress) -> Result<()> {
        let flags = if offset == 0 { OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE } else { OpenFlags::WRITE };
        let handle = match self.sftp.open(self.raw(path)?, flags, FileAttributes::empty()).await {
            Ok(opened) => opened.handle,
            Err(e) => return Err(self.explain(e, path).await),
        };
        self.sure = offset;
        let mut file = Writer::new(self.sftp.clone(), handle.clone(), offset, self.limits.write_len);
        let result = pump(from, &mut file, offset, progress).await;
        self.sure = file.confirmed();
        drop(file);
        match result {
            Ok(_) => match self.close_handle(handle).await {
                Ok(()) => Ok(()),
                Err(e) => Err(self.explain(e, path).await),
            },
            Err(fault) => {
                let error = self.fault(fault, true, path).await;
                if !matches!(error, Error::ConnectionLost) {
                    let _ = self.close_handle(handle).await;
                }
                Err(error)
            }
        }
    }

    async fn unpack(&mut self, folder: &str, mut archive: Box<dyn AsyncRead + Send + Unpin>) -> Result<()> {
        check(folder)?;
        // Neither owner nor time from the archive, just like files that are uploaded one by one.
        let mut command = b"tar -xof - -C ".to_vec();
        command.extend(quoted(&self.names.to_bytes(folder)));
        let (mut answers, channel) = self.ssh.channel_open_session().await.map_err(ssh_error)?.split();
        let mut to = channel.make_writer();
        let command = {
            channel.exec(true, command).await.map_err(ssh_error)?;
            Command(Some(channel))
        };
        let listen = async {
            let (mut status, mut words) = (None, Vec::new());
            while let Some(message) = answers.wait().await {
                match message {
                    ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                    ChannelMsg::ExtendedData { data, .. } if words.len() < 2000 => words.extend_from_slice(&data[..data.len().min(2000)]),
                    ChannelMsg::Failure | ChannelMsg::Close => break,
                    _ => {}
                }
            }
            (status, words)
        };
        let mut listen = std::pin::pin!(listen);
        let feed = async {
            let sent = pump(&mut archive, &mut to, 0, &Progress::default()).await;
            if let Some(channel) = &command.0 {
                let _ = channel.eof().await;
            }
            sent
        };
        let end = tokio::select! {
            // It may end before it has read everything.
            end = &mut listen => Some(end),
            sent = feed => match sent {
                Err(Fault::Write(e)) if e.kind() == std::io::ErrorKind::TimedOut => None,
                _ => tokio::time::timeout(STALLED, &mut listen).await.ok(),
            },
        };
        let Some((status, words)) = end.filter(|_| !self.ssh.is_closed()) else { return Err(Error::ConnectionLost) };
        match status {
            Some(0) => Ok(()),
            // Not found, or not allowed to run.
            None | Some(126 | 127) => Err(Error::Unsupported),
            Some(_) => Err(Error::from_text(&String::from_utf8_lossy(&words))),
        }
    }

    async fn move_all(&mut self, moves: &[Move]) -> Vec<Result<()>> {
        let me = &*self;
        some_at_a_time(moves.iter().map(|m| me.move_one(m)).collect()).await
    }

    fn sure(&self) -> Option<u64> {
        Some(self.sure)
    }

    async fn keep_alive(&mut self) -> Result<()> {
        // The SSH layer does it by itself. This only finds out whether it still works.
        if self.ssh.is_closed() { Err(Error::ConnectionLost) } else { Ok(()) }
    }

    async fn close(&mut self) {
        let _ = self.sftp.close_session();
        let _ = self.ssh.disconnect(russh::Disconnect::ByApplication, "", "").await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_gets_out_of_the_marks() {
        assert_eq!(quoted(b"/a b/$(x)`y`"), b"'/a b/$(x)`y`'");
        assert_eq!(quoted(b"/it's; rm"), br"'/it'\''s; rm'");
    }
}
