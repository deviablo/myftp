//! Folders on this computer, described like those on a server.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::SystemTime;

use crate::{Entry, Error, Kind, Result};

/// Everything in a folder. Blocks, so do not call it where a window is drawn.
pub fn list(folder: &Path) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    for item in std::fs::read_dir(folder).map_err(plain)? {
        let item = item.map_err(plain)?;
        // Deleted while we were looking.
        if let Ok(entry) = describe(&item.path()) {
            out.push(entry);
        }
    }
    Ok(out)
}

/// For a link, everything but the name describes what it points to.
pub fn describe(path: &Path) -> Result<Entry> {
    let own = std::fs::symlink_metadata(path).map_err(plain)?;
    let link = if own.is_symlink() { Some(std::fs::read_link(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()) } else { None };
    let meta = std::fs::metadata(path);
    let raw = path.file_name().unwrap_or_default();
    let kind = match &meta {
        // A name that is not UTF-8 cannot be handed around as text. It is shown, but stays where it is.
        _ if raw.to_str().is_none() => Kind::Other,
        Ok(m) if m.is_dir() => Kind::Folder,
        Ok(m) if m.is_file() => Kind::File,
        _ => Kind::Other,
    };
    let meta = meta.unwrap_or(own);
    Ok(Entry { name: raw.to_string_lossy().into_owned(), kind, link, size: (kind == Kind::File).then_some(meta.len()), modified: meta.modified().ok(), mode: Some(meta.permissions().mode() & 0o7777) })
}

pub fn create_folder(path: &Path) -> Result<()> {
    std::fs::create_dir(path).map_err(plain)
}

/// Fails with `Exists` instead of replacing something.
pub fn rename(from: &Path, to: &Path) -> Result<()> {
    // Only the spelling changes, on a drive that takes both for the same.
    let same = || Some(std::fs::canonicalize(from).ok()? == std::fs::canonicalize(to).ok()?);
    if std::fs::symlink_metadata(to).is_ok() && !(from.parent() == to.parent() && same() == Some(true) && std::fs::symlink_metadata(from).is_ok_and(|m| !m.is_symlink())) {
        return Err(Error::Exists);
    }
    if std::fs::symlink_metadata(to).is_ok() {
        // The same file, so only the way it is written changes.
        return std::fs::rename(from, to).map_err(plain);
    }
    rename_new(from, to).map_err(plain)
}

/// Never replaces anything, not even what has turned up a moment ago.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    use rustix::io::Errno;
    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        // USB sticks and network drives often cannot do this.
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        result => Ok(result?),
    }
}

pub(crate) fn set_modified(path: &Path, at: SystemTime) -> io::Result<()> {
    std::fs::File::options().write(true).open(path)?.set_modified(at)
}

/// Moves things from one folder to another one on the same drive. Returns those that stay because the name is taken there.
pub fn move_into(from: &Path, names: &[String], to: &Path) -> Result<Vec<String>> {
    let mut taken = Vec::new();
    for name in names {
        if !crate::path::is_safe_name(name) {
            return Err(Error::BadName);
        }
        match rename(&from.join(name), &to.join(name)) {
            Err(Error::Exists) => taken.push(name.clone()),
            result => result?,
        }
    }
    Ok(taken)
}

pub(crate) fn plain(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::NotFound => Error::NotFound,
        io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        io::ErrorKind::AlreadyExists => Error::Exists,
        _ => Error::local(e),
    }
}

/// For the app's own files, which nobody else should read or change.
/// Either the old or the new content is there, whatever happens in between.
pub(crate) fn write_private(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let folder = file.parent().unwrap_or(Path::new("."));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    let new = file.with_extension("new");
    // Left behind by a crash. A new one is made, or it would keep its old permissions.
    let _ = std::fs::remove_file(&new);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(new, file)?;
    std::fs::File::open(folder)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn a_folder_with_everything() {
        let dir = tempfile::tempdir().unwrap();
        let at = |n: &str| dir.path().join(n);
        std::fs::write(at("a.txt"), "abc").unwrap();
        create_folder(&at("sub")).unwrap();
        std::os::unix::fs::symlink("sub", at("link")).unwrap();
        std::os::unix::fs::symlink("nowhere", at("broken")).unwrap();
        std::fs::write(dir.path().join(std::ffi::OsStr::from_bytes(b"B\xFCcher")), "").unwrap();
        let mut all = list(dir.path()).unwrap();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        let seen: Vec<_> = all.iter().map(|e| (e.name.as_str(), e.kind, e.link.as_deref(), e.size)).collect();
        assert_eq!(seen, [("B\u{FFFD}cher", Kind::Other, None, None), ("a.txt", Kind::File, None, Some(3)), ("broken", Kind::Other, Some("nowhere"), None), ("link", Kind::Folder, Some("sub"), None), ("sub", Kind::Folder, None, None)]);

        assert!(matches!(create_folder(&at("sub")), Err(Error::Exists)));
        assert!(matches!(rename(&at("a.txt"), &at("sub")), Err(Error::Exists)));
        assert!(matches!(rename(&at("a.txt"), &at("broken")), Err(Error::Exists)), "a broken link is something, too");
        assert!(matches!(list(&at("nope")), Err(Error::NotFound)));
        rename(&at("a.txt"), &at("b.txt")).unwrap();
        assert_eq!(std::fs::read_to_string(at("b.txt")).unwrap(), "abc");
    }

    #[test]
    fn a_hard_link_to_the_same_file_is_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "abc").unwrap();
        std::fs::hard_link(dir.path().join("a"), dir.path().join("b")).unwrap();
        assert!(matches!(rename(&dir.path().join("a"), &dir.path().join("b")), Err(Error::Exists)));
    }
}
