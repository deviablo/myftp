//! File names that are not UTF-8, as older servers have them.
//!
//! They are shown as Latin-1, and the bytes behind them are remembered per path, so that opening or deleting such
//! a file asks for exactly the bytes the server listed.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex};

use crate::path;

#[derive(Debug, Clone, Default)]
pub(crate) struct Names(Arc<Mutex<HashMap<String, Vec<u8>>>>);

/// Put behind text that was not UTF-8. From the private use area, so no real name ends with it.
const ODD: char = '\u{F8FE}';

impl Names {
    /// Remembers how `name` in `folder` is really spelled.
    pub fn learn(&self, folder: &str, name: &str, raw: Option<Vec<u8>>) {
        let path = path::join(folder, name);
        let mut known = self.0.lock().unwrap();
        match raw {
            Some(raw) => known.insert(path, raw),
            None => known.remove(&path),
        };
    }

    /// The names of a whole listing of `folder`. Each gets its own spelling: `B\xFC` and `Bü` look the same as text, and
    /// deleting the one must never hit the other.
    pub fn learn_all(&self, folder: &str, raw: Vec<Vec<u8>>) -> Vec<String> {
        let mut taken: HashSet<String> = raw.iter().filter_map(|r| std::str::from_utf8(r).ok().map(String::from)).collect();
        let mut names = Vec::with_capacity(raw.len());
        for raw in raw {
            names.push(match String::from_utf8(raw) {
                Ok(name) => {
                    self.learn(folder, &name, None);
                    name
                }
                Err(e) => {
                    let raw = e.into_bytes();
                    let mut name = from_latin1(&raw);
                    if taken.contains(&name) {
                        name = raw.iter().map(|b| if b.is_ascii() { char::from(*b).to_string() } else { format!("%{b:02X}") }).collect();
                    }
                    while taken.contains(&name) {
                        name.push('%');
                    }
                    taken.insert(name.clone());
                    self.learn(folder, &name, Some(raw));
                    name
                }
            });
        }
        names
    }

    pub fn to_bytes(&self, path: &str) -> Vec<u8> {
        let known = self.0.lock().unwrap();
        if known.is_empty() {
            return path.as_bytes().to_vec();
        }
        let mut out = Vec::with_capacity(path.len());
        let mut start = 0;
        for end in path.match_indices('/').map(|(i, _)| i).chain([path.len()]) {
            out.extend_from_slice(known.get(&path[..end]).map_or(&path.as_bytes()[start..end], Vec::as_slice));
            if end < path.len() {
                out.push(b'/');
            }
            start = end + 1;
        }
        out
    }

    /// Splits the mark off a line that came through the encoding below.
    pub fn unmark(line: &str) -> (&str, bool) {
        match line.strip_suffix(ODD) {
            Some(line) => (line, true),
            None => (line, false),
        }
    }
}

pub(crate) fn from_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(*b)).collect()
}

pub(crate) fn to_latin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?')).collect()
}

/// For FTP, where names only ever appear inside of command and listing lines.
impl suppaftp::Encoding for Names {
    fn decode(&self, bytes: &[u8]) -> String {
        match std::str::from_utf8(bytes) {
            Ok(text) => text.to_string(),
            Err(_) => format!("{}{ODD}", from_latin1(bytes).trim_end_matches(['\r', '\n'])),
        }
    }

    fn encode(&self, line: &str) -> io::Result<Vec<u8>> {
        let (line, end) = match line.strip_suffix("\r\n") {
            Some(line) => (line, "\r\n"),
            None => (line, ""),
        };
        // Paths are always absolute, so the path starts at the first slash. Logins are no paths.
        let start = line.find('/').filter(|_| !line.starts_with("PASS ") && !line.starts_with("USER "));
        let (verb, path) = line.split_at(start.unwrap_or(line.len()));
        Ok([verb.as_bytes(), &self.to_bytes(path), end.as_bytes()].concat())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use suppaftp::Encoding;

    #[test]
    fn odd_names_survive_the_round_trip() {
        let names = Names::default();
        let line = names.decode(b"B\xFCcher");
        let (name, odd) = Names::unmark(&line);
        assert_eq!((name, odd), ("Bücher", true));
        names.learn("/www", name, Some(to_latin1(name)));
        assert_eq!(names.encode("RETR /www/Bücher/ä.txt\r\n").unwrap(), [b"RETR /www/B\xFCcher/".as_slice(), "ä.txt\r\n".as_bytes()].concat());
        // The same name in another folder is another file.
        assert_eq!(names.encode("RETR /x/Bücher\r\n").unwrap(), "RETR /x/Bücher\r\n".as_bytes());
        names.learn("/www", name, None);
        assert_eq!(names.to_bytes("/www/Bücher"), "/www/Bücher".as_bytes());
    }
}
