//! Asks GitHub for the newest version. Only on request, and nothing is downloaded or installed.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

use crate::{Error, Result};

const HOST: &str = "github.com";
const PATIENCE: Duration = Duration::from_secs(15);

/// The newest version, if it is newer than this one.
pub async fn newer_version() -> Result<Option<String>> {
    let answer = tokio::time::timeout(PATIENCE, ask()).await.map_err(|_| Error::Unreachable)??;
    let newest = version_in(&answer).ok_or_else(|| Error::Server("GitHub names no version".into()))?;
    Ok((numbers(newest) > numbers(env!("CARGO_PKG_VERSION"))).then(|| newest.to_owned()))
}

/// This address leads on to the newest release, and where to is all it takes. So a single question without any content
/// is enough, and nothing in it tells anything about this computer.
async fn ask() -> Result<String> {
    let stream = TcpStream::connect((HOST, 443)).await.map_err(|_| Error::Unreachable)?;
    let certificates = tokio::task::spawn_blocking(rustls_native_certs::load_native_certs).await.expect("does not panic").certs;
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(certificates);
    let failed = |e: &dyn std::fmt::Display| Error::Encryption(e.to_string());
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions().map_err(|e| failed(&e))?.with_root_certificates(roots).with_no_client_auth();
    let name = ServerName::try_from(HOST).expect("is a name");
    let mut stream = TlsConnector::from(Arc::new(config)).connect(name, stream).await.map_err(|e| failed(&e))?;
    let path = env!("CARGO_PKG_REPOSITORY").trim_start_matches("https://github.com");
    stream.write_all(format!("HEAD {path}/releases/latest HTTP/1.1\r\nHost: {HOST}\r\nUser-Agent: MyFTP\r\nConnection: close\r\n\r\n").as_bytes()).await.map_err(|_| Error::ConnectionLost)?;
    let mut answer = Vec::new();
    // Some end without saying goodbye. What counts is whether the line we need is there.
    let _ = stream.take(64 * 1024).read_to_end(&mut answer).await;
    Ok(String::from_utf8_lossy(&answer).into_owned())
}

/// Of an answer that leads on to an address such as `…/releases/tag/v1.2.0`.
fn version_in(answer: &str) -> Option<&str> {
    let mut lines = answer.lines().take_while(|l| !l.is_empty());
    if !lines.next()?.split(' ').nth(1)?.starts_with('3') {
        return None;
    }
    let address = lines.filter_map(|l| l.split_once(':')).find(|(name, _)| name.eq_ignore_ascii_case("location"))?.1;
    let (_, version) = address.trim().rsplit_once("/tag/v")?;
    numbers(version).map(|_| version)
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let parts: Option<Vec<u32>> = version.split('.').map(|p| p.parse().ok()).collect();
    parts?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_version() {
        let answer = |to: &str| format!("HTTP/1.1 302 Found\r\nDate: today\r\nlocation: {to}\r\n\r\nLocation: /tag/v9.9.9\r\n");
        assert_eq!(version_in(&answer("https://github.com/a/b/releases/tag/v1.10.2")), Some("1.10.2"));
        for wrong in ["https://github.com/a/b/releases", "/tag/v", "/tag/v1.2", "/tag/v1.2.x", "/tag/v1.2.3.4", ""] {
            assert_eq!(version_in(&answer(wrong)), None, "{wrong}");
        }
        assert_eq!(version_in("HTTP/1.1 200 OK\r\nLocation: /tag/v1.0.0\r\n\r\n"), None);
        assert_eq!(version_in(""), None);
    }

    #[test]
    fn compares_numbers_and_not_letters() {
        assert!(numbers("1.10.0") > numbers("1.9.9") && numbers("2.0.0") > numbers("1.99.0"));
        assert!(numbers(env!("CARGO_PKG_VERSION")).is_some());
    }
}
