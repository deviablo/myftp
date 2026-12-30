//! Many small files at once. Each file on its own means asking the server many times and waiting for every answer.
//! Here they arrive as one archive, which `tar` on the server unpacks while it is still on its way. No archive is ever
//! stored, neither here nor there.
//!
//! The files land in a hidden folder that nobody else can look into, under plain numbers. So no name from this computer
//! ever gets into a command or an archive. Only when all of them are complete they move to where they belong, each in
//! one step. Whatever does not work this way is left for the usual one.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

use crate::path::join;
use crate::transfer::{growing_name, local_stamp, Work};
use crate::{remove_tree, Entry, Error, Kind, Line, Move, Progress, Protocol, Remote, Result};

/// Bigger ones are better off alone: then they can go on after an interruption.
pub(crate) const SMALL: u64 = 8_000_000;
/// An interruption costs no more than this.
pub(crate) const BYTES: u64 = 32_000_000;
pub(crate) const FILES: usize = 500;
/// From here on it is worth it.
pub(crate) const WORTH: usize = 100;

const PATIENCE: Duration = Duration::from_secs(10);
const BLOCK: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    Open,
    Placed,
    /// Has to go the usual way.
    Alone,
}

pub(crate) struct Part {
    pub id: u64,
    pub progress: Progress,
    pub fate: Fate,
    source: PathBuf,
    dest: String,
    overwrite: bool,
    /// How much of it went into the archive, if that was all of it.
    sent: Option<u64>,
}

impl Part {
    pub fn new(id: u64, source: PathBuf, dest: String, overwrite: bool, progress: Progress) -> Part {
        Part { id, progress, fate: Fate::Open, source, dest, overwrite, sent: None }
    }

    fn is_wanted(&self) -> bool {
        self.fate == Fate::Open && !self.progress.is_cancelled()
    }
}

pub(crate) struct Pack {
    /// The hidden folder is created in here.
    base: String,
    /// Permissions for new files.
    mode: u32,
    pub parts: Vec<Part>,
    folder: Option<String>,
    /// Everything was unpacked and looked at. What is missing in the folder now has been moved.
    arrived: bool,
    /// Hidden folders that are of no use any more.
    litter: Vec<String>,
}

impl Pack {
    pub fn new(base: &str, mode: u32, parts: Vec<Part>) -> Pack {
        Pack { base: base.into(), mode, parts, folder: None, arrived: false, litter: Vec::new() }
    }

    /// Ends early once none of the files is wanted any more.
    pub async fn run(&mut self, line: &mut Line) -> Result<()> {
        let all: Vec<Progress> = self.parts.iter().map(|p| p.progress.clone()).collect();
        let total = Progress::default();
        let nobody = async {
            for p in &all {
                p.cancelled().await;
            }
        };
        let mut work = std::pin::pin!(line.persist(self, &total));
        tokio::select! {
            r = &mut work => r,
            _ = nobody => {
                // Not simply dropped: files that are just being moved would be neither here nor there.
                total.cancel();
                work.await
            }
        }
    }

    pub fn has_leftovers(&self) -> bool {
        self.folder.is_some() || !self.litter.is_empty()
    }

    pub async fn discard(&mut self, line: &mut Line) -> Result<()> {
        let mut result = Ok(());
        for _ in 0..3 {
            result = self.tidy(line.remote().await?).await;
            match &result {
                Err(e) if e.is_transient() => line.hang_up(),
                _ => break,
            }
        }
        result
    }

    async fn tidy(&mut self, remote: &mut dyn Remote) -> Result<()> {
        self.arrived = false;
        self.litter.extend(self.folder.take());
        while let Some(folder) = self.litter.last() {
            remove(remote, &self.base, folder).await?;
            self.litter.pop();
        }
        Ok(())
    }

    async fn fill(&mut self, remote: &mut dyn Remote, total: &Progress) -> Result<()> {
        let name = growing_name("upload");
        let folder = join(&self.base, &name);
        self.folder = Some(name);
        create_private(remote, &folder).await?;
        let (writer, reader) = tokio::io::duplex(256 * 1024);
        let (_, unpacked) = tokio::select! {
            _ = total.cancelled() => return Err(Error::Cancelled),
            r = async { tokio::join!(produce(&mut self.parts, self.mode, writer, total), remote.unpack(&folder, Box::new(reader))) } => r,
        };
        unpacked?;
        let there = sizes(remote, &folder).await?;
        for (i, part) in self.parts.iter_mut().enumerate().filter(|(_, p)| p.fate == Fate::Open) {
            if part.sent.is_some() && there.get(&i.to_string()) != part.sent.as_ref() {
                part.fate = Fate::Alone;
            }
        }
        self.arrived = true;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Work for Pack {
    async fn attempt(&mut self, remote: &mut dyn Remote, total: &Progress) -> Result<()> {
        let folder = match &self.folder {
            Some(name) if self.arrived => {
                // The connection broke while the files were being moved. Those that are gone from here have made it.
                let folder = join(&self.base, name);
                let there = sizes(remote, &folder).await?;
                for (i, part) in self.parts.iter_mut().enumerate().filter(|(_, p)| p.fate == Fate::Open && p.sent.is_some()) {
                    if !there.contains_key(&i.to_string()) {
                        part.fate = match remote.size(&part.dest).await {
                            Ok(size) if size == part.sent => Fate::Placed,
                            Err(e) if e.is_transient() => return Err(e),
                            _ => Fate::Alone,
                        };
                    }
                }
                folder
            }
            _ => {
                // Cleaned up at the end. What the lost connection had begun may still be going on in there.
                self.litter.extend(self.folder.take());
                self.fill(remote, total).await?;
                join(&self.base, self.folder.as_ref().expect("was just filled"))
            }
        };
        if total.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let (which, moves): (Vec<usize>, Vec<Move>) = self.parts.iter().enumerate().filter(|(_, p)| p.is_wanted() && p.sent.is_some()).map(|(i, p)| (i, Move { from: join(&folder, &i.to_string()), to: p.dest.clone(), overwrite: p.overwrite })).unzip();
        let mut lost = None;
        for (i, result) in which.into_iter().zip(remote.move_all(&moves).await) {
            match result {
                Ok(()) => self.parts[i].fate = Fate::Placed,
                Err(e) if e.is_transient() => lost = Some(e),
                Err(_) => self.parts[i].fate = Fate::Alone,
            }
        }
        if let Some(e) = lost {
            return Err(e);
        }
        // The files are in place. An empty hidden folder is no reason to call that failed, and there is a second try later.
        let _ = self.tidy(remote).await;
        Ok(())
    }
}

/// Writes the archive. A file that cannot be read, or changes meanwhile, is left for the usual way, which knows what to
/// tell about it.
async fn produce(parts: &mut [Part], mode: u32, mut to: DuplexStream, total: &Progress) {
    let mut buffer = vec![0; 64 * 1024];
    let mut done = 0;
    for (i, part) in parts.iter_mut().enumerate() {
        part.sent = None;
        if !part.is_wanted() {
            continue;
        }
        part.progress.set(0);
        let (Ok(stamp), Ok(mut file)) = (local_stamp(&part.source).await, fs::File::open(&part.source).await) else {
            part.fate = Fate::Alone;
            continue;
        };
        let length = stamp.0.unwrap_or(0);
        if length > SMALL {
            part.fate = Fate::Alone;
            continue;
        }
        // Nobody listens any more. Why, the other side knows.
        if to.write_all(&header(&i.to_string(), mode, length, seconds(stamp.1))).await.is_err() {
            return;
        }
        let (mut left, mut whole) = (length as usize, true);
        while left > 0 {
            let room = left.min(buffer.len());
            let n = match if whole { file.read(&mut buffer[..room]).await } else { Ok(0) } {
                Ok(n) if n > 0 => n,
                _ => {
                    // The length was announced, so it has to be filled up with something.
                    whole = false;
                    buffer[..room].fill(0);
                    room
                }
            };
            if to.write_all(&buffer[..n]).await.is_err() {
                return;
            }
            left -= n;
            done += n as u64;
            part.progress.set(length - left as u64);
            total.set(done);
        }
        if to.write_all(&[0; BLOCK][..padding(length)]).await.is_err() {
            return;
        }
        if whole && local_stamp(&part.source).await.is_ok_and(|s| s == stamp) {
            part.sent = Some(length);
        } else {
            part.fate = Fate::Alone;
        }
    }
    // Two empty blocks are the end.
    if to.write_all(&[0; 2 * BLOCK]).await.is_ok() {
        let _ = to.shutdown().await;
    }
}

/// As many as fit into an archive.
fn seconds(at: Option<SystemTime>) -> u64 {
    at.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()).min(0o77_777_777_777)
}

fn padding(length: u64) -> usize {
    (BLOCK - (length % BLOCK as u64) as usize) % BLOCK
}

/// Of one file in an archive, in the form every `tar` since 1988 understands.
fn header(name: &str, mode: u32, length: u64, modified: u64) -> [u8; BLOCK] {
    let mut h = [0; BLOCK];
    let mut put = |at: usize, text: &str| h[at..at + text.len()].copy_from_slice(text.as_bytes());
    put(0, name);
    put(100, &format!("{:07o}", mode & 0o777));
    put(108, "0000000");
    put(116, "0000000");
    put(124, &format!("{length:011o}"));
    put(136, &format!("{modified:011o}"));
    // The checksum counts itself as spaces.
    put(148, "        ");
    put(156, "0");
    put(257, "ustar");
    put(263, "00");
    let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

async fn create_private(remote: &mut dyn Remote, folder: &str) -> Result<()> {
    remote.create_folder(folder).await?;
    // The special bits stay: with them, files belong to the group of the folder.
    let mode = remote.stat(folder).await?.mode.ok_or(Error::Unsupported)?;
    remote.set_mode(folder, mode & 0o7000 | 0o700).await
}

async fn sizes(remote: &mut dyn Remote, folder: &str) -> Result<HashMap<String, u64>> {
    Ok(remote.list(folder).await?.into_iter().filter(|e| e.kind == Kind::File && e.link.is_none()).filter_map(|e| Some((e.name, e.size?))).collect())
}

async fn remove(remote: &mut dyn Remote, base: &str, name: &str) -> Result<()> {
    let entry = Entry { name: name.into(), kind: Kind::Folder, link: None, size: None, modified: None, mode: None };
    // A command that was called off, or a lost connection, may still be at work in there for a moment.
    for pause in [0, 100, 300, 1000, 3000] {
        tokio::time::sleep(Duration::from_millis(pause)).await;
        match remove_tree(remote, base, &entry, &Progress::default()).await {
            Err(e) if e.is_transient() => return Err(e),
            _ => {}
        }
        match remote.stat(&join(base, name)).await {
            Err(Error::NotFound) => return Ok(()),
            Err(e) if e.is_transient() => return Err(e),
            _ => {}
        }
    }
    Err(Error::Server("the folder does not go away".into()))
}

/// Finds out by trying whether the server unpacks archives, and puts the files where we see them. Returns the
/// permissions new files get there, or `None` if it does not work.
pub(crate) async fn probe(remote: &mut dyn Remote, base: &str) -> Result<Option<u32>> {
    if remote.protocol() != Protocol::Sftp {
        return Ok(None);
    }
    let name = growing_name("upload");
    let folder = join(base, &name);
    let result = match create_private(remote, &folder).await {
        Ok(()) => try_out(remote, &folder).await,
        Err(e) => Err(e),
    };
    match (result, remove(remote, base, &name).await) {
        (Err(e), _) | (_, Err(e)) if e.is_transient() => Err(e),
        (Ok(mode), Ok(())) => Ok(mode),
        _ => Ok(None),
    }
}

async fn try_out(remote: &mut dyn Remote, folder: &str) -> Result<Option<u32>> {
    const TEXT: &[u8] = b"My FTP";
    let (usual, unpacked) = (join(folder, "usual"), join(folder, "unpacked"));
    remote.write(&usual, 0, &mut tokio::io::empty(), &Progress::default()).await?;
    let Some(mode) = remote.stat(&usual).await?.mode.map(|m| m & 0o777) else { return Ok(None) };
    let archive = [&header("unpacked", mode, TEXT.len() as u64, seconds(Some(SystemTime::now()))), TEXT, &[0; BLOCK][..padding(TEXT.len() as u64)], &[0; 2 * BLOCK]].concat();
    match tokio::time::timeout(PATIENCE, remote.unpack(folder, Box::new(std::io::Cursor::new(archive)))).await {
        Ok(result) => result?,
        Err(_) => return Ok(None),
    }
    let entry = remote.stat(&unpacked).await?;
    Ok((entry.size == Some(TEXT.len() as u64) && entry.mode.map(|m| m & 0o777) == Some(mode)).then_some(mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_archive_as_tar_wants_it() {
        let h = header("7", 0o644, 1000, 0);
        assert_eq!((&h[..2], &h[100..108], &h[124..136], &h[257..265]), (&b"7\0"[..], &b"0000644\0"[..], &b"00000001750\0"[..], &b"ustar\x0000"[..]));
        let sum: u32 = h.iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { u32::from(*b) }).sum();
        assert_eq!(&h[148..156], format!("{sum:06o}\0 ").as_bytes());
        assert_eq!([0, 1, 511, 512, 513].map(padding), [0, 511, 1, 0, 511]);
    }
}
