//! Reads addresses as people paste them, such as `sftp://anna@example.org:2222/www`.

use crate::Protocol;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Address {
    pub protocol: Protocol,
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub path: Option<String>,
}

/// `None` if there is no usable host name in it. A password in the address is dropped on purpose.
pub fn parse(text: &str) -> Option<Address> {
    let text = text.trim();
    let (protocol, rest) = match text.split_once("://") {
        Some((scheme, rest)) => {
            let protocol = match scheme.to_ascii_lowercase().as_str() {
                "sftp" | "ssh" => Protocol::Sftp,
                "ftps" | "ftpes" => Protocol::Ftps,
                // What providers write even if their server can encrypt. Doing without is a decision of its own.
                "ftp" => Protocol::Auto,
                _ => return None,
            };
            (protocol, rest)
        }
        None => (Protocol::Auto, text),
    };
    // Passwords may contain "/" and "@", so the last "@" counts. One in the path only does without a login before it.
    let slash = rest.find('/').unwrap_or(rest.len());
    let at = rest[..slash].rfind('@').or_else(|| rest.find(':').filter(|c| *c < slash).and_then(|c| rest.rfind('@').filter(|a| *a > c && rest[c + 1..slash].parse::<u16>().is_err())));
    let (login, rest) = match at {
        Some(at) => (Some(&rest[..at]), &rest[at + 1..]),
        None => (None, rest),
    };
    let user = login.map(|l| l.split(':').next().unwrap_or(l)).filter(|u| !u.is_empty()).map(decode);
    let slash = rest.find('/').unwrap_or(rest.len());
    let (server, path) = rest.split_at(slash);
    let (host, port) = if let Some(inner) = server.strip_prefix('[') {
        let (host, tail) = inner.split_once(']')?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        (host, tail.strip_prefix(':'))
    } else if server.matches(':').count() > 1 {
        server.parse::<std::net::Ipv6Addr>().ok()?;
        (server, None)
    } else {
        match server.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (server, None),
        }
    };
    let port = match port {
        Some("") | None => None,
        Some(p) => Some(p.parse::<u16>().ok().filter(|p| *p > 0)?),
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(Address { protocol, user, host: host.to_lowercase(), port, path: Some(path).filter(|p| p.len() > 1).map(decode) })
}

/// Undoes `%20` and the like; anything that is not a valid escape stays as it is.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| bytes.get(i + 1..i + 3)).flatten().filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        match hex.and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_address() {
        let a = parse(" sftp://anna@Example.org:2222/www/a%20b ").unwrap();
        assert_eq!(a, Address { protocol: Protocol::Sftp, user: Some("anna".into()), host: "example.org".into(), port: Some(2222), path: Some("/www/a b".into()) });
    }

    #[test]
    fn bare_host_is_automatic() {
        let a = parse("example.org").unwrap();
        assert_eq!((a.protocol, a.host.as_str(), a.port, a.path), (Protocol::Auto, "example.org", None, None));
    }

    #[test]
    fn nobody_loses_encryption_by_pasting() {
        assert_eq!(parse("ftp://example.org").unwrap().protocol, Protocol::Auto);
    }

    #[test]
    fn password_is_dropped() {
        for text in ["ftp://anna:secret@example.org", "ftp://anna:se@cret@example.org/", "ftp://anna:s/e@example.org"] {
            let a = parse(text).unwrap();
            assert_eq!((a.user.as_deref(), a.host.as_str()), (Some("anna"), "example.org"), "{text}");
            assert!(!format!("{a:?}").contains("cret"));
        }
    }

    #[test]
    fn at_sign_in_the_path() {
        let a = parse("example.org:21/a@b").unwrap();
        assert_eq!((a.user, a.host.as_str(), a.port, a.path.as_deref()), (None, "example.org", Some(21), Some("/a@b")));
    }

    #[test]
    fn ipv6() {
        assert_eq!(parse("sftp://[::1]:22/").unwrap().host, "::1");
        assert_eq!(parse("fe80::1").unwrap().port, None);
    }

    #[test]
    fn nonsense() {
        for text in ["", "   ", "http://example.org", "sftp://", "a b", "example.org:99999", "example.org:abc", "[nope]:1"] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }
}
