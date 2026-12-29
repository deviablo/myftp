//! Paths on the server: absolute, with "/", whatever this computer uses.

use crate::{Error, Result};

pub fn join(folder: &str, name: &str) -> String {
    format!("{}/{name}", folder.trim_end_matches('/'))
}

/// The folder something is in. The top folder is its own parent.
pub fn parent(path: &str) -> &str {
    match path.trim_end_matches('/').rfind('/') {
        Some(0) | None => "/",
        Some(at) => &path[..at],
    }
}

pub fn name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// A name comes from the server, so it must not be able to lead out of the folder it was listed in.
pub fn is_safe_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

/// Line breaks would end an FTP command early and smuggle in a second one.
pub(crate) fn check(path: &str) -> Result<()> {
    if path.starts_with('/') && !path.contains(['\r', '\n', '\0']) {
        Ok(())
    } else {
        Err(Error::BadName)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts() {
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/a/", "b"), "/a/b");
        assert_eq!((parent("/a/b"), parent("/a"), parent("/"), parent("/a/b/")), ("/a", "/", "/", "/a"));
        assert_eq!((name("/a/b"), name("/a/"), name("/")), ("b", "a", ""));
    }

    #[test]
    fn names_that_lead_elsewhere() {
        for bad in ["", ".", "..", "../x", "a/b", "a\0"] {
            assert!(!is_safe_name(bad), "{bad:?}");
        }
        assert!(is_safe_name("..a") && is_safe_name("a b"));
        assert!(check("/a\r\nDELE b").is_err() && check("a").is_err() && check("/a b").is_ok());
    }
}
