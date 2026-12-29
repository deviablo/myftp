//! How things are called and written. Everything a user reads about an error is here.

use crate::l10n::{code, f, t};
use crate::ui::visible;
use ftp_core::{CertificateProblem, Error, Protocol, Side};
use gtk::glib;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn local(seconds: i64) -> Option<glib::DateTime> {
    glib::DateTime::from_unix_local(seconds).ok()
}

fn days_ago(at: &glib::DateTime) -> Option<i64> {
    let midnight = |d: &glib::DateTime| glib::Date::from_dmy(d.day_of_month() as u8, month(d.month()), d.year() as u16).ok();
    let now = glib::DateTime::now_local().ok()?;
    Some(midnight(&now)?.julian() as i64 - midnight(at)?.julian() as i64)
}

fn month(n: i32) -> glib::DateMonth {
    use glib::DateMonth::*;
    [January, February, March, April, May, June, July, August, September, October, November, December][(n - 1).clamp(0, 11) as usize]
}

/// The way the region of the user writes dates, or today and yesterday.
pub fn day(seconds: i64) -> String {
    let Some(at) = local(seconds) else { return String::new() };
    match days_ago(&at) {
        Some(0) => t("Today"),
        Some(1) => t("Yesterday"),
        _ => at.format("%x").map(|s| s.to_string()).unwrap_or_default(),
    }
}

/// The day, and for today also the time: that is when it matters.
pub fn when(at: SystemTime) -> String {
    let seconds = match at.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    let day = day(seconds);
    match local(seconds).filter(|at| days_ago(at) == Some(0)).and_then(|at| at.format("%H:%M").ok()) {
        Some(time) => format!("{day}, {time}"),
        None => day,
    }
}

pub fn size(b: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut unit) = (b as f64, 0);
    while v >= 1000.0 && unit < 4 {
        v /= 1000.0;
        unit += 1;
    }
    let digits = if unit > 1 && v < 100.0 { 1 } else { 0 };
    let mut s = format!("{v:.digits$}");
    if let Some(short) = s.strip_suffix(".0") {
        s = short.to_string();
    }
    if code() != "en" {
        s = s.replace('.', ",");
    }
    format!("{s} {}", units[unit])
}

/// Size and date, whichever of them is known.
pub fn facts(size_: Option<u64>, modified: Option<SystemTime>) -> String {
    let parts: Vec<String> = [size_.map(size), modified.map(when)].into_iter().flatten().collect();
    if parts.is_empty() { t("unknown") } else { parts.join(", ") }
}

pub fn left(rest: Duration) -> String {
    let s = rest.as_secs().max(1) as usize;
    if s < 60 {
        if s == 1 { t("1 second left") } else { f("{0} seconds left", &[&s]) }
    } else if s < 3600 {
        let m = s.div_ceil(60);
        if m == 1 { t("1 minute left") } else { f("{0} minutes left", &[&m]) }
    } else {
        f("{0} hours {1} minutes left", &[&(s / 3600), &(s % 3600 / 60)])
    }
}

pub fn percent(part: f64) -> String {
    format!("{} %", (part.clamp(0.0, 1.0) * 100.0).floor())
}

pub fn protocol(p: Protocol) -> &'static str {
    match p {
        Protocol::Auto => "",
        Protocol::Sftp => "SFTP",
        Protocol::Ftps => "FTPS",
        Protocol::Ftp => "FTP",
    }
}

/// `SFTP, encrypted`
pub fn connection(p: Protocol) -> String {
    format!("{}, {}", protocol(p), if p == Protocol::Ftp { t("not encrypted") } else { t("encrypted") })
}

pub fn files(n: usize) -> String {
    if n == 1 { t("1 file") } else { f("{0:N0} files", &[&n]) }
}

/// A few words, for lists.
pub fn short(e: &Error) -> String {
    match e {
        Error::PermissionDenied => t("no permission"),
        Error::Exists => t("already exists"),
        Error::NotFound => t("not found"),
        Error::DiskFull(_) => t("disk full"),
        Error::BadName => t("unusable name"),
        Error::SourceChanged => t("changed meanwhile"),
        e if e.is_transient() => t("connection lost"),
        _ => t("failed"),
    }
}

/// Servers may say anything, and as much as they like.
fn clip(text: &str) -> String {
    let mut short: String = visible(text).chars().take(300).collect();
    if text.chars().nth(300).is_some() {
        short.push('…');
    }
    short
}

/// What happened and, where it helps, what to do about it.
pub fn error(e: &Error) -> String {
    match e {
        Error::UnknownHost => t("There is no server with this address. Check the spelling and your internet connection."),
        Error::Unreachable => t("The server does not answer. Check the address and your internet connection."),
        Error::ConnectionLost => t("The connection was lost."),
        Error::WrongProtocol => t("The server answers, but not with this type of connection. Check the type of connection and the port under “More details”."),
        Error::LoginFailed => t("The server does not accept the user name or the password."),
        Error::KeyNeedsPassphrase => t("The key file is protected with a password."),
        Error::BadKeyFile(_) => t("The key file cannot be read. Choose the private key, not the file that ends with “.pub”."),
        Error::UnknownKey { .. } => t("The server is not known yet."),
        Error::KeyChanged { .. } => t("The code of the server has changed. Somebody could be pretending to be your server, so nothing was sent."),
        Error::UntrustedCertificate { .. } => t("The identity of the server cannot be verified."),
        Error::Encryption(_) => t("The encrypted connection could not be set up."),
        Error::NoEncryption => t("The server offers no encryption. If you want to connect anyway, choose “FTP” under “More details”."),
        Error::NotFound => t("It no longer exists."),
        Error::PermissionDenied => t("You have no permission for this."),
        Error::Exists => t("Something with this name already exists."),
        Error::DiskFull(Side::Computer) => t("There is no space left on this PC."),
        Error::DiskFull(Side::Server) => t("There is no space left on the server."),
        Error::BadName => t("This name cannot be used."),
        Error::Unsupported => t("The server does not support this."),
        Error::NotAFile => t("This is not a file."),
        Error::Incomplete { .. } => t("The file arrived incomplete."),
        Error::ChangedOnServer => t("The file on the server was changed meanwhile."),
        Error::SourceChanged => t("The file was changed during the transfer."),
        Error::LeftAside { path, .. } => f("The new file could not take its place. The old one is now called {0}.", &[&visible(path)]),
        Error::LeftTorn { cause } => format!("{} {}", error(cause), t("The file on the server is incomplete now. Upload it again.")),
        Error::Cancelled => t("Stopped"),
        // The system only speaks the languages that are installed, often just English.
        Error::Local(e) if e.kind() == std::io::ErrorKind::ReadOnlyFilesystem => t("This drive is read-only."),
        Error::Local(e) if e.raw_os_error().is_some() => f("System error {0}", &[&e.raw_os_error().unwrap_or(0).to_string()]),
        Error::Local(e) => f("This PC reports: {0}", &[&e.to_string()]),
        Error::Server(s) => f("The server reports: {0}", &[&clip(s)]),
    }
}

pub fn certificate(p: &CertificateProblem) -> String {
    match p {
        CertificateProblem::Expired => t("Its certificate has expired."),
        CertificateProblem::WrongName => t("Its certificate is made out to another address."),
        CertificateProblem::UnknownIssuer => t("Its certificate was not issued by a known authority."),
        CertificateProblem::Other(_) => t("Its certificate is not valid."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        let all: Vec<_> = [0, 999, 1000, 48_210, 999_999, 2_310_000, 184_000_000, 5_000_000_000].map(size).into();
        assert_eq!(all, ["0 B", "999 B", "1 KB", "48 KB", "1000 KB", "2.3 MB", "184 MB", "5 GB"]);
    }

    #[test]
    fn time_left() {
        assert_eq!([1, 59, 60, 61, 3599, 3660].map(|s| left(Duration::from_secs(s))), ["1 second left", "59 seconds left", "1 minute left", "2 minutes left", "60 minutes left", "1 hours 1 minutes left"]);
    }
}
