use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use suppaftp::list::{File as Listed, ListParser};
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsStream, ImplAsyncFtpStream};
use suppaftp::types::FileType;
use suppaftp::{Encoding, FtpError, FtpResult, Mode, Status};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::TcpStream;

use crate::names::{to_latin1, Names};
use crate::path::{self, check};
use crate::sftp::{LISTING, MANY};
use crate::progress::{pump, Fault};
use crate::tls::Checker;
use crate::{Account, Entry, Error, Kind, Progress, Protocol, Remote, Result, Side};

/// One type for both: without encryption the second half simply stays unused.
type Stream = ImplAsyncFtpStream<AsyncRustlsStream>;

pub(crate) struct Ftp {
    ftp: Stream,
    encrypted: bool,
    names: Names,
    /// Listings in a format made for programs, instead of one made for people.
    mlst: bool,
    /// Tells the exact time of a file, even if the listing does not. Assumed until it refuses.
    mdtm: bool,
    /// Lets us set the time of a file.
    mfmt: bool,
    /// The real folders in a folder, for deleting.
    folders: HashMap<String, HashSet<String>>,
    /// An answer is missing or does not match its question any more. Nothing after that could be trusted.
    broken: bool,
}

const ANSWER: Duration = Duration::from_secs(30);
/// After the last byte some servers take their time to scan or move the file.
const COMPLETION: Duration = Duration::from_secs(180);

impl Ftp {
    /// `checker` decides about the certificate; without one, everything is sent in the clear.
    pub async fn open(stream: TcpStream, account: &Account, port: u16, checker: Option<Checker>, names: Names) -> Result<Ftp> {
        let v6 = stream.peer_addr().is_ok_and(|a| a.is_ipv6() && a.ip().to_canonical().is_ipv6());
        let encrypted = checker.is_some();
        let mut ftp: Stream = match checker {
            None => Stream::connect_with_stream(stream).await.map_err(map)?,
            Some(checker) => {
                // Control and data share this, because some servers only take data connections that resume the session.
                let connector = AsyncRustlsConnector::from(tokio_rustls::TlsConnector::from(checker.config()?));
                let secured = if port == 990 {
                    Stream::connect_secure_implicit_with_stream(stream, connector, &account.host).await
                } else {
                    Stream::connect_with_stream(stream).await.map_err(map)?.into_secure(connector, &account.host).await
                };
                secured.map_err(|e| match (checker.reason.lock().unwrap().take(), e) {
                    (Some(reason), _) => reason,
                    (None, FtpError::UnexpectedResponse(_)) => Error::NoEncryption,
                    (None, e) => map(e),
                })?
            }
        };
        ftp.set_encoding(names.clone()).await;
        // The address in the answer is often a private one behind a router. The right one is where we are connected.
        ftp.set_passive_nat_workaround(true);
        if v6 {
            ftp.set_mode(Mode::ExtendedPassive);
        }
        // Without one, "anonymous" with any password is the custom.
        let user = if account.user.is_empty() { "anonymous" } else { &account.user };
        ftp.login(user, account.password.as_deref().unwrap_or("")).await.map_err(|e| match map(e) {
            Error::Server(_) | Error::PermissionDenied | Error::NotFound => Error::LoginFailed,
            e => e,
        })?;
        let features = match ftp.feat().await {
            Ok(features) => features,
            Err(FtpError::UnexpectedResponse(_)) => Default::default(),
            Err(e) => return Err(map(e)),
        };
        let has = |name: &str| features.keys().any(|k| k.eq_ignore_ascii_case(name));
        let mlst = has("MLST") || has("MLSD");
        if has("UTF8") {
            // Most have it on anyway and some refuse to be told.
            let _ = ftp.opts("UTF8", Some("ON")).await;
        }
        ftp.transfer_type(FileType::Binary).await.map_err(map)?;
        Ok(Ftp { ftp, encrypted, names, mlst, mdtm: true, mfmt: has("MFMT"), folders: HashMap::new(), broken: false })
    }

    /// Everything a listing command has to say, line by line.
    async fn lines(&mut self, command: &str) -> Result<Vec<String>> {
        let question = async {
            let (_, mut stream) = self.ftp.custom_data_command(command, &[Status::AboutToSend, Status::AlreadyOpen]).await?;
            let mut bytes = Vec::new();
            // Many FTPS servers just hang up instead of saying goodbye.
            match (&mut stream).take(LONGEST).read_to_end(&mut bytes).await {
                Err(e) if e.kind() != std::io::ErrorKind::UnexpectedEof => return Err(FtpError::ConnectionError(e)),
                _ if bytes.len() as u64 == LONGEST => return Err(FtpError::BadResponse),
                _ => {}
            }
            stream.finish().await?;
            Ok(bytes)
        };
        let bytes = limited(LISTING, &mut self.broken, question).await?;
        // Every line becomes much more than it was.
        if bytes.iter().filter(|b| **b == b'\n').count() > MANY {
            return Err(Error::Server("the folder never ends".into()));
        }
        Ok(bytes.split(|b| *b == b'\n').map(|l| self.names.decode(l)).collect())
    }

    /// The names get their final spelling here. Those that lead elsewhere are left out.
    fn learn(&self, folder: &str, mut found: Vec<(Entry, bool)>) -> Vec<Entry> {
        let above = path::join(folder, "");
        for (entry, _) in &mut found {
            // Some servers put the whole path there.
            if let Some(name) = entry.name.strip_prefix(&above) {
                entry.name = name.to_string();
            }
        }
        found.retain(|(e, _)| path::is_safe_name(&e.name));
        let raw = found.iter().map(|(e, odd)| if *odd { to_latin1(&e.name) } else { e.name.clone().into_bytes() }).collect();
        self.names.learn_all(folder, raw).into_iter().zip(found).map(|(name, (entry, _))| Entry { name, ..entry }).collect()
    }

    /// The folder we are in, in the format made for people.
    async fn list_classic(&mut self, folder: &str) -> Result<Vec<Entry>> {
        // "-a" also shows hidden files. Servers that do not know it find nothing or complain.
        let mut lines = match self.lines("LIST -a").await {
            Ok(l) => l,
            Err(e) if e.is_transient() => return Err(e),
            Err(_) => Vec::new(),
        };
        if lines.iter().all(|l| classic(Names::unmark(l).0).is_none()) {
            lines = self.lines("LIST").await?;
        }
        let mut found = Vec::new();
        let mut unread = None;
        for line in &lines {
            let (line, odd) = Names::unmark(line);
            let line = line.trim_end_matches('\r');
            match classic(line) {
                Some(entry) => found.push((entry, odd)),
                None if line.trim().is_empty() || line.to_ascii_lowercase().starts_with("total") => {}
                // Better an error than a file that is silently missing.
                None if looks_like_entry(line) => return Err(unreadable(line)),
                None => unread = Some(line),
            }
        }
        match unread {
            // Or a folder that wrongly looks empty.
            Some(line) if found.is_empty() => Err(unreadable(line)),
            _ => Ok(self.learn(folder, found)),
        }
    }

    /// Goes there and asks where that is. The bytes, because only they are the same every time.
    async fn whereabouts(&mut self, path: &str) -> Result<Vec<u8>> {
        answer(&mut self.broken, self.ftp.cwd(path)).await?;
        let answer = answer(&mut self.broken, self.ftp.custom_command("PWD", &[Status::PathCreated])).await?;
        let quote = |b: &u8| *b == b'"';
        let (from, to) = (answer.body.iter().position(quote).unwrap_or(0), answer.body.iter().rposition(quote).unwrap_or(0));
        // Quotes inside of it are doubled.
        let mut at = answer.body.get(from + 1..to).unwrap_or_default().to_vec();
        let mut double = false;
        at.retain(|b| {
            double = quote(b) && !double;
            !quote(b) || double
        });
        Ok(at)
    }

    /// For links in old-style listings, which do not say what is behind them.
    async fn look_behind(&mut self, path: &str) -> Result<(Kind, Option<u64>)> {
        match answer(&mut self.broken, self.ftp.cwd(path)).await {
            Ok(()) => return Ok((Kind::Folder, None)),
            Err(e) if e.is_transient() => return Err(e),
            Err(_) => {}
        }
        match answer(&mut self.broken, self.ftp.size(path)).await {
            Ok(size) => Ok((Kind::File, Some(size as u64))),
            Err(e) if e.is_transient() => Err(e),
            Err(_) => Ok((Kind::Other, None)),
        }
    }

    /// What went wrong with the data connection is told on the control connection, sometimes.
    async fn after(&mut self, stream: suppaftp::tokio::TransferStream<AsyncRustlsStream>, fault: Fault, writing: bool) -> Error {
        match (fault, writing) {
            // Dropping it leaves the server's answer for the next command to clear away.
            (Fault::Cancelled, _) => Error::Cancelled,
            (Fault::Read(e), true) | (Fault::Write(e), false) => Error::local(e),
            _ => {
                // From now on there may be one answer too many on the way.
                self.broken = true;
                let told = tokio::time::timeout(Duration::from_secs(10), self.ftp.abort(stream)).await;
                match told {
                    Ok(Err(FtpError::UnexpectedResponse(r))) => match map(FtpError::UnexpectedResponse(r)) {
                        Error::Server(_) => Error::ConnectionLost,
                        e => e,
                    },
                    _ => Error::ConnectionLost,
                }
            }
        }
    }
}

/// Every question gets a time limit, and none is asked on a line that is out of step.
async fn answer<T>(broken: &mut bool, question: impl Future<Output = FtpResult<T>>) -> Result<T> {
    limited(ANSWER, broken, question).await
}

async fn limited<T>(limit: Duration, broken: &mut bool, question: impl Future<Output = FtpResult<T>>) -> Result<T> {
    if *broken {
        return Err(Error::ConnectionLost);
    }
    // Whoever stops waiting leaves an answer behind that the next question would take for its own.
    *broken = true;
    let result = match tokio::time::timeout(limit, question).await {
        Ok(result) => result.map_err(map),
        Err(_) => Err(Error::ConnectionLost),
    };
    *broken = matches!(&result, Err(e) if e.is_transient() || matches!(e, Error::Encryption(_)));
    result
}

fn map(e: FtpError) -> Error {
    match e {
        FtpError::ConnectionError(e) if e.kind() == std::io::ErrorKind::InvalidInput => Error::BadName,
        FtpError::ConnectionError(_) | FtpError::BadResponse | FtpError::InvalidAddress(_) | FtpError::DataConnectionAlreadyOpen => Error::ConnectionLost,
        FtpError::SecureError(text) => Error::Encryption(text),
        FtpError::UnexpectedResponse(r) => {
            let text = String::from_utf8_lossy(&r.body).into_owned();
            match r.status {
                Status::NotAvailable | Status::CannotOpenDataConnection | Status::TransferAborted => Error::ConnectionLost,
                Status::NotLoggedIn | Status::InvalidCredentials | Status::StoringNeedAccount => Error::LoginFailed,
                Status::ExceededStorage | Status::RequestedActionNotTaken => Error::DiskFull(Side::Server),
                Status::BadCommand | Status::NotImplemented | Status::NotImplementedParameter | Status::CommandNotImplemented => Error::Unsupported,
                Status::BadFilename => match Error::from_text(&text) {
                    // What vsftpd says about folders one may not write to is only "Could not create file."
                    Error::Server(_) => Error::PermissionDenied,
                    e => e,
                },
                _ => Error::from_text(&text),
            }
        }
    }
}

/// Reads `type=file;size=5;modify=20260102030405;UNIX.mode=0644; name`.
fn facts(line: &str) -> Option<Entry> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (facts, name) = line.split_once(' ')?;
    let mut entry = Entry { name: name.to_string(), kind: Kind::Other, link: None, size: None, modified: None, mode: None };
    for fact in facts.split(';') {
        let Some((key, value)) = fact.split_once('=') else { continue };
        match key.to_ascii_lowercase().as_str() {
            "type" => {
                let low = value.to_ascii_lowercase();
                match low.as_str() {
                    "file" => entry.kind = Kind::File,
                    "dir" => entry.kind = Kind::Folder,
                    // The folder itself and the one above.
                    "cdir" | "pdir" => return None,
                    _ if low.contains("link") => entry.link = Some(value.split_once(':').map_or("", |(_, target)| target).to_string()),
                    _ => {}
                }
            }
            "size" => entry.size = value.parse().ok(),
            "modify" => entry.modified = time(value),
            "unix.mode" => entry.mode = u32::from_str_radix(value, 8).ok().map(|m| m & 0o7777),
            _ => {}
        }
    }
    if entry.kind == Kind::Folder {
        entry.size = None;
    }
    Some(entry)
}

/// `YYYYMMDDhhmmss`, the way back from [`time`].
fn stamp(seconds: u64) -> String {
    // Days in years that begin in March, so that the odd day of a leap year is the last one.
    let (days, s) = (seconds / 86400 + 719_468, seconds % 86400);
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (d, m) = (day - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    format!("{:04}{m:02}{d:02}{:02}{:02}{:02}", era * 400 + year + u64::from(m <= 2), s / 3600, s / 60 % 60, s % 60)
}

/// `YYYYMMDDHHMMSS`, always in UTC.
fn time(text: &str) -> Option<SystemTime> {
    let digits = text.get(..14).filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
    let n = |from: usize, to: usize| digits[from..to].parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(4, 6)?, n(6, 8)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days since 1970, counting years from March so that the leap day comes last.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + d - 1 - 719468;
    let seconds = days * 86400 + n(8, 10)? * 3600 + n(10, 12)? * 60 + n(12, 14)?;
    Some(UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).ok()?))
}

/// A listing beyond this is no folder but an attack.
const LONGEST: u64 = 128 * 1024 * 1024;

fn unreadable(line: &str) -> Error {
    Error::Server(format!("unreadable listing: {line}"))
}

/// `drwxr-xr-x`, perhaps with a sign for further rules behind it.
fn looks_like_entry(line: &str) -> bool {
    let bits = line.as_bytes();
    bits.len() > 10 && b"-dlbcpsD".contains(&bits[0]) && bits[1..10].iter().all(|b| b"-rwxsStTlL".contains(b))
}

/// Reads a line as `ls -l` or as Windows prints it.
fn classic(line: &str) -> Option<Entry> {
    if looks_like_entry(line) {
        return unix(line);
    }
    let file: Listed = ListParser::parse_dos(line).ok()?;
    let kind = if file.is_directory() { Kind::Folder } else { Kind::File };
    Some(Entry { name: file.name().to_string(), kind, link: None, size: (kind == Kind::File).then(|| file.size() as u64), modified: Some(file.modified()), mode: None })
}

/// The name begins exactly one space after the date, and may begin with more spaces of its own. That matters: deleting
/// " a" must not delete "a".
fn unix(line: &str) -> Option<Entry> {
    // Every word with the place where it ends.
    let words: Vec<(&str, usize)> = line.split(' ').scan(0, |at, w| {
        *at += w.len() + 1;
        Some((w, *at - 1))
    }).filter(|(w, _)| !w.is_empty()).collect();
    let number = |w: &str| !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit());
    let day = |w: &str| w.trim_end_matches('.').parse::<u8>().is_ok_and(|d| (1..=31).contains(&d));
    let clock = |w: &str| w.split_once(':').is_some_and(|(h, m)| number(h) && m.starts_with(|c: char| c.is_ascii_digit()));
    // Names of owners and groups may have spaces, so the first thing that looks like a size and a date counts.
    let (size, end, date) = (1..words.len()).find_map(|i| {
        let word = |n: usize| words.get(i + n).map_or("", |w| w.0);
        let size = number(word(0)).then(|| word(0).parse::<u64>().ok())?;
        if !number(word(1)) && !word(1).contains('-') && day(word(2)) && (clock(word(3)) || word(3).len() == 4 && number(word(3))) {
            return Some((size, words[i + 3].1, format!("{} {} {}", word(1), word(2), word(3))));
        }
        let iso = word(1).len() == 10 && word(1).split('-').count() == 3 && word(1).split('-').all(number);
        (iso && clock(word(2))).then(|| (size, words[i + 2].1, String::new()))
    })?;
    let name = line.get(end + 1..).filter(|n| !n.is_empty())?;
    // Only the date is left to it, and other languages than English it does not know.
    let modified = ListParser::parse_posix(&format!("-rw-r--r-- 1 a a 0 {date} x")).ok().map(|f| f.modified());
    let bits = line.as_bytes();
    let mode = (1..10).fold(0, |m, i| m << 1 | u32::from(!b"-STlL".contains(&bits[i])));
    let mut entry = Entry { name: name.to_string(), kind: Kind::Other, link: None, size: None, modified, mode: Some(mode) };
    match bits[0] {
        b'-' => (entry.kind, entry.size) = (Kind::File, size),
        b'd' => entry.kind = Kind::Folder,
        // With two arrows, nobody can tell where the name ends. It keeps all of it, so that it matches no other file.
        b'l' => entry.link = Some(match name.split_once(" -> ") {
            Some((own, target)) if !target.contains(" -> ") => {
                entry.name = own.to_string();
                target.to_string()
            }
            _ => String::new(),
        }),
        _ => {}
    }
    Some(entry)
}

#[async_trait]
impl Remote for Ftp {
    fn protocol(&self) -> Protocol {
        if self.encrypted { Protocol::Ftps } else { Protocol::Ftp }
    }

    async fn home(&mut self) -> Result<String> {
        let home = answer(&mut self.broken, self.ftp.pwd()).await?;
        // Windows servers may answer with something else entirely.
        Ok(if home.starts_with('/') && !Names::unmark(&home).1 { home } else { "/".into() })
    }

    async fn list(&mut self, folder: &str) -> Result<Vec<Entry>> {
        check(folder)?;
        // Going there first works for names with spaces and dashes, and fails with a clear message.
        answer(&mut self.broken, self.ftp.cwd(folder)).await?;
        self.folders.remove(folder);
        let mut entries = None;
        if self.mlst {
            match self.lines("MLSD").await {
                Ok(lines) => {
                    let lines: Vec<_> = lines.iter().map(|l| Names::unmark(l)).collect();
                    entries = Some(self.learn(folder, lines.into_iter().filter_map(|(l, odd)| Some((facts(l)?, odd))).collect()));
                }
                Err(Error::Unsupported) => self.mlst = false,
                Err(e) => return Err(e),
            }
        }
        let mut entries = match entries {
            Some(entries) => entries,
            None => self.list_classic(folder).await?,
        };
        // Each one costs a question or two, so not for folders full of links.
        let unclear = !self.mlst;
        for entry in entries.iter_mut().filter(|e| e.link.as_ref().is_some_and(|l| !unclear || !l.is_empty())).take(50) {
            (entry.kind, entry.size) = self.look_behind(&path::join(folder, &entry.name)).await?;
        }
        Ok(entries)
    }

    async fn stat(&mut self, path: &str) -> Result<Entry> {
        check(path)?;
        if path::name(path).is_empty() {
            return Ok(Entry { name: String::new(), kind: Kind::Folder, link: None, size: None, modified: None, mode: None });
        }
        if self.mlst {
            match answer(&mut self.broken, self.ftp.mlst(Some(path))).await {
                Ok(line) => {
                    if let Some(entry) = facts(Names::unmark(line.trim_start()).0) {
                        let mut entry = Entry { name: path::name(path).to_string(), ..entry };
                        if entry.link.is_some() {
                            (entry.kind, entry.size) = self.look_behind(path).await?;
                        }
                        return Ok(entry);
                    }
                }
                Err(e @ (Error::NotFound | Error::ConnectionLost)) => return Err(e),
                Err(_) => {}
            }
        }
        // Without that command, only a look into the folder tells what something is.
        let (found, trouble) = match self.list(path::parent(path)).await {
            Ok(entries) => (entries.into_iter().find(|e| e.name == path::name(path)), None),
            Err(e) if e.is_transient() => return Err(e),
            Err(e) => (None, Some(e)),
        };
        let mut entry = match found {
            Some(entry) => entry,
            // Hidden files are not always listed.
            None => match self.look_behind(path).await? {
                // "Not found" must be certain: something else could take the place of the file then.
                (Kind::Other, _) => return Err(trouble.unwrap_or(Error::NotFound)),
                (kind, size) => Entry { name: path::name(path).to_string(), kind, link: None, size, modified: None, mode: None },
            },
        };
        if self.mdtm && entry.kind == Kind::File {
            match answer(&mut self.broken, self.ftp.custom_command(format!("MDTM {path}"), &[Status::File])).await {
                Ok(r) => entry.modified = String::from_utf8_lossy(&r.body).split_whitespace().last().and_then(time),
                Err(e) if e.is_transient() => return Err(e),
                Err(_) => self.mdtm = false,
            }
        }
        Ok(entry)
    }

    async fn size(&mut self, path: &str) -> Result<Option<u64>> {
        check(path)?;
        match answer(&mut self.broken, self.ftp.size(path)).await {
            Ok(size) => Ok(Some(size as u64)),
            Err(e) if e.is_transient() => Err(e),
            Err(_) => Ok(self.stat(path).await?.size),
        }
    }

    async fn resolve(&mut self, _path: &str) -> Result<Option<String>> {
        Ok(None)
    }

    async fn create_folder(&mut self, path: &str) -> Result<()> {
        check(path)?;
        match answer(&mut self.broken, self.ftp.mkdir(path)).await {
            // Often there is no reason given, or a wrong one.
            Err(e) if !e.is_transient() && self.stat(path).await.is_ok() => Err(Error::Exists),
            result => result,
        }
    }

    async fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        // Most servers would replace the other file without a word.
        match self.stat(to).await {
            Ok(_) => Err(Error::Exists),
            Err(Error::NotFound) => self.replace(from, to).await,
            Err(e) => Err(e),
        }
    }

    async fn replace(&mut self, from: &str, to: &str) -> Result<()> {
        check(from)?;
        check(to)?;
        answer(&mut self.broken, self.ftp.rename(from, to)).await
    }

    async fn remove_file(&mut self, path: &str) -> Result<()> {
        check(path)?;
        answer(&mut self.broken, self.ftp.rm(path)).await
    }

    async fn remove_folder(&mut self, path: &str) -> Result<()> {
        check(path)?;
        answer(&mut self.broken, self.ftp.rmdir(path)).await
    }

    async fn set_mode(&mut self, path: &str, mode: u32) -> Result<()> {
        check(path)?;
        answer(&mut self.broken, self.ftp.site(format!("CHMOD {:o} {path}", mode & 0o7777))).await.map(|_| ())
    }

    async fn remove_unless_folder(&mut self, path: &str) -> Result<bool> {
        // Deleting it like a file only works for a link. That a real folder refuses proves nothing, though: a link does,
        // too, if we may not change the folder it is in.
        let refused = match self.remove_file(path).await {
            Ok(()) => return Ok(false),
            Err(e) if e.is_transient() => return Err(e),
            Err(e) => e,
        };
        let above = path::parent(path);
        // Behind a link, many servers are suddenly somewhere else.
        let (mut expected, real) = (self.whereabouts(above).await?, self.whereabouts(path).await?);
        while expected.last() == Some(&b'/') {
            expected.pop();
        }
        let raw = self.names.to_bytes(path);
        expected.extend(&raw[raw.iter().rposition(|b| *b == b'/').unwrap_or(0)..]);
        if real != expected {
            return Err(refused);
        }
        // And the listing made for people tells links apart.
        if !self.folders.contains_key(above) {
            answer(&mut self.broken, self.ftp.cwd(above)).await?;
            let real = self.list_classic(above).await?.into_iter().filter(|e| e.kind == Kind::Folder).map(|e| e.name).collect();
            self.folders.insert(above.to_string(), real);
        }
        if !self.folders[above].contains(path::name(path)) {
            return Err(refused);
        }
        // If the server hides links even there, "permission denied" is also what a link would have said. An attempt to
        // delete the folder itself, which does nothing as long as something is in it, has to clear that up.
        if matches!(refused, Error::PermissionDenied) {
            return match self.remove_folder(path).await {
                Ok(()) => Ok(false),
                Err(Error::Server(text)) if text.to_lowercase().contains("not empty") => Ok(true),
                Err(e) if e.is_transient() => Err(e),
                Err(_) => Err(refused),
            };
        }
        Ok(true)
    }

    fn tells_time(&self) -> bool {
        self.mlst || self.mdtm
    }

    fn lists_time(&self) -> bool {
        self.mlst
    }

    async fn set_modified(&mut self, path: &str, at: SystemTime) -> Result<()> {
        check(path)?;
        if !self.mfmt {
            return Err(Error::Unsupported);
        }
        let at = at.duration_since(UNIX_EPOCH).map_err(|_| Error::Unsupported)?.as_secs();
        let result = answer(&mut self.broken, self.ftp.custom_command(format!("MFMT {} {path}", stamp(at)), &[Status::File])).await.map(drop);
        // Not once more for every file.
        if matches!(result, Err(Error::Unsupported)) {
            self.mfmt = false;
        }
        result
    }

    fn is_broken(&self) -> bool {
        self.broken
    }

    async fn read(&mut self, path: &str, offset: u64, to: &mut (dyn AsyncWrite + Send + Unpin), progress: &Progress) -> Result<()> {
        check(path)?;
        answer(&mut self.broken, self.ftp.resume_transfer(offset as usize)).await?;
        let mut stream = answer(&mut self.broken, self.ftp.retr_as_stream(path)).await?;
        match pump(&mut stream, to, offset, progress).await {
            Ok(_) => limited(COMPLETION, &mut self.broken, stream.finish()).await,
            // Many FTPS servers just hang up instead of saying goodbye. But so does somebody who cuts the line, so the
            // size has to prove that this is all.
            Err(Fault::Read(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                limited(COMPLETION, &mut self.broken, stream.finish()).await?;
                match answer(&mut self.broken, self.ftp.size(path)).await {
                    Ok(size) if size as u64 == progress.done() => Ok(()),
                    Ok(size) => Err(Error::Incomplete { expected: size as u64, actual: progress.done() }),
                    Err(e) => Err(e),
                }
            }
            Err(fault) => Err(self.after(stream, fault, false).await),
        }
    }

    async fn write(&mut self, path: &str, offset: u64, from: &mut (dyn AsyncRead + Send + Unpin), progress: &Progress) -> Result<()> {
        check(path)?;
        // Continues at an exact place. Appending would go wrong if the server is still busy with the lost attempt.
        answer(&mut self.broken, self.ftp.resume_transfer(offset as usize)).await?;
        let mut stream = answer(&mut self.broken, self.ftp.put_with_stream(path)).await?;
        match pump(from, &mut stream, offset, progress).await {
            Ok(_) => limited(COMPLETION, &mut self.broken, stream.finish()).await,
            Err(fault) => Err(self.after(stream, fault, true).await),
        }
    }

    async fn keep_alive(&mut self) -> Result<()> {
        answer(&mut self.broken, self.ftp.noop()).await
    }

    async fn close(&mut self) {
        if !self.broken {
            let _ = tokio::time::timeout(Duration::from_secs(2), self.ftp.quit()).await;
        }
        self.broken = true;
    }
}

/// Routers forget a control connection that is silent during a long transfer, unless it shows signs of life.
pub(crate) fn keep_line_open(stream: &TcpStream) {
    let keep = socket2::TcpKeepalive::new().with_time(Duration::from_secs(60)).with_interval(Duration::from_secs(30));
    let _ = socket2::SockRef::from(stream).set_tcp_keepalive(&keep);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_there_and_back() {
        for (seconds, text) in [(0, "19700101000000"), (951_782_400, "20000229000000"), (1_767_323_045, "20260102030405"), (4_107_542_399, "21000228235959"), (4_107_542_400, "21000301000000"), (1_798_761_599, "20261231235959")] {
            assert_eq!(stamp(seconds), text);
            assert_eq!(time(text), Some(UNIX_EPOCH + Duration::from_secs(seconds)));
        }
    }

    #[test]
    fn modern_listing() {
        let e = facts("type=file;size=5;modify=20260102030405.123;UNIX.mode=0644; a; b.txt\r\n").unwrap();
        assert_eq!((e.name.as_str(), e.kind, e.size, e.mode), ("a; b.txt", Kind::File, Some(5), Some(0o644)));
        assert_eq!(e.modified, Some(UNIX_EPOCH + Duration::from_secs(1767323045)));
        assert_eq!(facts("type=cdir;modify=20260102030405; .").map(|e| e.name), None);
        let link = facts("type=OS.unix=slink:/target; l").unwrap();
        assert_eq!((link.kind, link.link.as_deref()), (Kind::Other, Some("/target")));
        assert_eq!(facts("Type=DIR; d").unwrap().kind, Kind::Folder);
    }

    #[test]
    fn dates() {
        for (text, seconds) in [("19700101000000", 0), ("20000229120000", 951825600), ("20240301000000", 1709251200)] {
            assert_eq!(time(text), Some(UNIX_EPOCH + Duration::from_secs(seconds)), "{text}");
        }
        for bad in ["", "2026", "20261301000000", "2026ä102030405"] {
            assert_eq!(time(bad), None, "{bad}");
        }
    }

    #[test]
    fn classic_listing() {
        let e = classic("-rw-r----- 1 anna www 1234 Nov 5 2024 my file.txt").unwrap();
        assert_eq!((e.name.as_str(), e.kind, e.size, e.mode), ("my file.txt", Kind::File, Some(1234), Some(0o640)));
        let link = classic("lrwxrwxrwx 1 anna www 7 Nov 5 2024 now -> old/now").unwrap();
        assert_eq!((link.name.as_str(), link.link.as_deref(), link.size), ("now", Some("old/now"), None));
        let dir = classic("10-19-20  03:19PM <DIR> pub").unwrap();
        assert_eq!((dir.name.as_str(), dir.kind, dir.mode), ("pub", Kind::Folder, None));
        assert!(classic("total 12").is_none());
        for (line, name) in [
            ("drwxr-xr-x+ 2 anna Domain Users 4096 Jan 15 12:30  two spaces", " two spaces"),
            ("drwxr-xr-x 2 anna www 4096 15. Mär 2024 x", ""),
            ("drwxr-xr-x 2 anna www 4096 Mär 15 2024 x", "x"),
            ("drwxr-xr-x 2 anna www 4096 2024-01-15 12:30 a 5 Jan 1 2020 b", "a 5 Jan 1 2020 b"),
        ] {
            assert_eq!(classic(line).map(|e| e.name).unwrap_or_default(), name, "{line}");
        }
        // Nobody can tell where this name ends, so it must not pass for another file.
        let two = classic("lrwxrwxrwx 1 anna www 7 Nov 5 2024 a -> b -> c").unwrap();
        assert_eq!((two.name.as_str(), two.kind), ("a -> b -> c", Kind::Other));
    }

    #[test]
    fn reasons_in_plain_text() {
        let from = |status, text: &str| map(FtpError::UnexpectedResponse(suppaftp::types::Response::new(status, text.as_bytes().to_vec())));
        assert!(matches!(from(Status::FileUnavailable, "550 Permission denied"), Error::PermissionDenied));
        assert!(matches!(from(Status::FileUnavailable, "550 x: No such file or directory"), Error::NotFound));
        assert!(matches!(from(Status::FileUnavailable, "550 x: File exists"), Error::Exists));
        assert!(matches!(from(Status::BadFilename, "553 Could not create file."), Error::PermissionDenied));
        assert!(matches!(from(Status::ExceededStorage, "552 full"), Error::DiskFull(Side::Server)));
        assert!(matches!(from(Status::NotAvailable, "421 Timeout"), Error::ConnectionLost));
    }
}
