//! An FTP server as from twenty years ago: no encryption, no machine-readable listings, few words.
//! It can also break off in the middle, which the modern one cannot be told to do.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::{PASSWORD, USER};

#[derive(Clone)]
pub struct Options {
    pub root: PathBuf,
    /// Whether RNTO may replace a file.
    pub renames_over: bool,
    /// The connection breaks after so many bytes of file content, once per number.
    pub cuts: Arc<Mutex<VecDeque<u64>>>,
    /// Breaks right after carrying out this command, before answering. Once.
    pub cut_after: Arc<Mutex<Option<&'static str>>>,
    pub full_after: Option<u64>,
    pub can_resume: bool,
    /// Shows links as what they point to.
    pub follow: bool,
    /// Sends more than there is.
    pub endless: bool,
    /// Tells the exact time of a file.
    pub exact: bool,
    /// Every command that was received.
    pub log: Arc<Mutex<Vec<String>>>,
}

impl Options {
    pub fn new(root: PathBuf) -> Options {
        Options { root, renames_over: false, cuts: Default::default(), cut_after: Default::default(), full_after: None, can_resume: true, follow: false, endless: false, exact: true, log: Default::default() }
    }
}

pub async fn start(options: Options) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream, options.clone()));
        }
    });
    port
}

fn list(folder: &Path, hidden: bool, follow: bool) -> Vec<u8> {
    let mut out = b"total 1\r\n".to_vec();
    for entry in std::fs::read_dir(folder).unwrap().flatten() {
        let name = entry.file_name();
        if !hidden && name.as_bytes().starts_with(b".") {
            continue;
        }
        let meta = if follow { std::fs::metadata(entry.path()).unwrap() } else { entry.metadata().unwrap() };
        let bits: String = (0..9).rev().map(|i| if meta.mode() >> i & 1 == 1 { ['x', 'w', 'r'][i % 3] } else { '-' }).collect();
        let kind = if meta.is_symlink() { 'l' } else if meta.is_dir() { 'd' } else { '-' };
        out.extend(format!("{kind}{bits} 1 anna www {} Nov 5 2024 ", meta.len()).bytes());
        out.extend(name.as_bytes());
        if let (false, Ok(target)) = (follow, std::fs::read_link(entry.path())) {
            out.extend(b" -> ");
            out.extend(target.as_os_str().as_bytes());
        }
        out.extend(b"\r\n");
    }
    out
}

/// `None` hangs up.
async fn serve(stream: TcpStream, o: Options) -> Option<()> {
    let mut control = BufReader::new(stream);
    control.write_all(b"220 Ready\r\n").await.ok()?;
    let (mut cwd, mut rest, mut from, mut user) = (PathBuf::new(), 0u64, None, String::new());
    let mut passive: Option<TcpListener> = None;
    loop {
        let mut line = Vec::new();
        if control.read_until(b'\n', &mut line).await.ok()? == 0 {
            return None;
        }
        while line.last().is_some_and(|b| b.is_ascii_control()) {
            line.pop();
        }
        o.log.lock().unwrap().push(String::from_utf8_lossy(&line).into_owned());
        let at = line.iter().position(|b| *b == b' ').unwrap_or(line.len());
        let (verb, arg) = (String::from_utf8_lossy(&line[..at]).to_uppercase(), line.get(at + 1..).unwrap_or_default().to_vec());
        let real = match arg.strip_prefix(b"/") {
            Some(path) => o.root.join(OsStr::from_bytes(path)),
            None => cwd.join(OsStr::from_bytes(&arg)),
        };
        let done = |result: std::io::Result<()>| match result {
            Ok(()) => "250 Done",
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => "550 Permission denied",
            Err(_) => "550 Failed",
        };
        let answer = match verb.as_str() {
            "USER" => {
                user = String::from_utf8_lossy(&arg).into_owned();
                "331 Password"
            }
            "PASS" if user == USER && arg == PASSWORD.as_bytes() => {
                cwd = o.root.clone();
                "230 Welcome"
            }
            "PASS" => "530 Login incorrect",
            "PWD" => {
                // Bytes, because the folder need not be UTF-8.
                let at = cwd.strip_prefix(&o.root).unwrap().as_os_str().as_bytes();
                control.write_all(&[b"257 \"/", at, b"\"\r\n"].concat()).await.ok()?;
                continue;
            }
            "MDTM" if o.exact => match std::fs::metadata(&real) {
                Ok(m) => &format!("213 {:014}", 20260101000000 + m.mtime() % 60),
                Err(_) => "550 No",
            },
            "TYPE" | "NOOP" => "200 Ok",
            "CWD" if real.is_dir() => {
                cwd = real;
                "250 Ok"
            }
            "CWD" => "550 Failed to change directory.",
            "SIZE" => match std::fs::metadata(&real) {
                Ok(m) if m.is_file() => &format!("213 {}", m.len()),
                _ => "550 Could not get file size.",
            },
            "REST" if o.can_resume => {
                rest = String::from_utf8_lossy(&arg).parse().unwrap();
                "350 Go on"
            }
            "MKD" => match std::fs::create_dir(&real) {
                Ok(()) => "257 Created",
                Err(_) => "550 Create directory operation failed.",
            },
            "RMD" => done(std::fs::remove_dir(&real)),
            "DELE" => done(std::fs::remove_file(&real)),
            "RNFR" => {
                from = Some(real);
                "350 And now?"
            }
            "RNTO" if real.exists() && !o.renames_over => "550 Rename failed.",
            "RNTO" => done(std::fs::rename(from.take().unwrap(), &real)),
            "PASV" => {
                let listener = TcpListener::bind("127.0.0.1:0").await.ok()?;
                let port = listener.local_addr().ok()?.port();
                passive = Some(listener);
                // An address behind a router that nobody can reach, as misconfigured servers send it.
                &format!("227 Entering Passive Mode (10,99,99,99,{},{})", port >> 8, port & 255)
            }
            "LIST" => {
                control.write_all(b"150 Here it comes\r\n").await.ok()?;
                let mut data = passive.take()?.accept().await.ok()?.0;
                data.write_all(&list(&cwd, arg == b"-a", o.follow)).await.ok()?;
                drop(data);
                "226 Done"
            }
            "RETR" | "STOR" => {
                let offset = std::mem::take(&mut rest);
                let file = if verb == "RETR" { std::fs::File::open(&real) } else { std::fs::OpenOptions::new().write(true).create(true).truncate(offset == 0).open(&real) };
                match file.map(tokio::fs::File::from_std) {
                    Err(_) => "553 Could not create file.",
                    Ok(mut file) => {
                        control.write_all(b"150 Go\r\n").await.ok()?;
                        let mut data = passive.take()?.accept().await.ok()?.0;
                        file.seek(std::io::SeekFrom::Start(offset)).await.ok()?;
                        for _ in 0..if o.endless { 3000 } else { 0 } {
                            if data.write_all(&[7; 32768]).await.is_err() {
                                break;
                            }
                        }
                        let mut cut = None;
                        let mut room = o.full_after;
                        let mut buffer = vec![0; 8192];
                        loop {
                            let n = if verb == "RETR" { file.read(&mut buffer).await.ok()? } else { data.read(&mut buffer).await.ok()? };
                            if n == 0 {
                                break "226 Complete";
                            }
                            if verb == "RETR" { data.write_all(&buffer[..n]).await.ok()? } else { file.write_all(&buffer[..n]).await.ok()? };
                            file.flush().await.ok()?;
                            // Empty files are not worth a cut.
                            cut = cut.or_else(|| o.cuts.lock().unwrap().pop_front());
                            if let Some(left) = &mut cut {
                                *left = left.saturating_sub(n as u64);
                                if *left == 0 {
                                    return None;
                                }
                            }
                            if let Some(left) = &mut room {
                                *left = left.saturating_sub(n as u64);
                                if *left == 0 {
                                    break "552 No room";
                                }
                            }
                        }
                    }
                }
            }
            "QUIT" => "221 Bye",
            _ => "502 Unknown command",
        };
        if o.cut_after.lock().unwrap().take_if(|c| *c == verb).is_some() {
            return None;
        }
        control.write_all(format!("{answer}\r\n").as_bytes()).await.ok()?;
    }
}
