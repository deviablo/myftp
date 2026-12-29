//! Pretend servers in a folder, for screenshots and for trying things out. Nothing leaves this PC.

use ftp_core::{Protocol, Server, Servers};
use std::path::Path;
use std::time::{Duration, SystemTime};

const PAGE: &str = "<!doctype html>\n<html lang=\"en\">\n<head>\n  <title>Studio Nord</title>\n</head>\n<body>\n  <h1>Hello from the north</h1>\n</body>\n</html>\n";

/// Creates what is missing. What was changed in an earlier demonstration stays.
pub fn prepare(dir: &Path) -> std::io::Result<()> {
    if dir.join("PC").exists() {
        return Ok(());
    }
    let file = |path: &str, size: u64, days: u64| -> std::io::Result<()> {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().expect("is in a folder"))?;
        let f = std::fs::File::create(&path)?;
        f.set_len(size)?;
        f.set_modified(SystemTime::now() - Duration::from_secs(days * 86400 + 3000))
    };
    for (path, size, days) in [
        ("Documents/contract.odt", 48_200, 39), ("Documents/offer.pdf", 310_000, 18), ("Pictures/beach.jpg", 4_200_000, 148), ("Pictures/harbour.jpg", 5_100_000, 147),
        ("Website/images/header.jpg", 905_000, 1), ("Website/images/summer.jpg", 2_400_000, 1), ("Website/flyer.pdf", 2_100_000, 1), ("Website/index.html", 12_990, 0),
        ("Website/news.html", 9_100, 0), ("Website/showreel.mp4", 21_000_000, 8), ("Website/team-2027.jpg", 3_400_000, 1), (".profile", 820, 360),
    ] {
        file(&format!("PC/{path}"), size, days)?;
    }
    for host in ["studio-nord.example", "photos.example.org", "192.168.1.20"] {
        for (path, size, days) in [
            ("httpdocs/assets/fonts/inter.woff2", 98_400, 301), ("httpdocs/assets/app.js", 48_210, 8), ("httpdocs/assets/style.css", 18_320, 7), ("httpdocs/images/header.jpg", 842_000, 55),
            ("httpdocs/images/logo.svg", 4_210, 348), ("httpdocs/images/team.jpg", 1_260_000, 101), ("httpdocs/.htaccess", 612, 320), ("httpdocs/contact.html", 7_340, 27),
            ("httpdocs/favicon.ico", 15_086, 348), ("httpdocs/prices.pdf", 2_310_000, 84), ("httpdocs/robots.txt", 128, 348), ("backups/site.tar.gz", 184_000_000, 27),
            ("logs/access.log", 5_210_000, 0), ("logs/error.log", 42_100, 0), (".bashrc", 3_520, 360),
        ] {
            file(&format!("Servers/{host}/{path}"), size, days)?;
        }
        std::fs::write(dir.join(format!("Servers/{host}/httpdocs/index.html")), PAGE)?;
        std::fs::create_dir_all(dir.join(format!("Servers/{host}/httpdocs/downloads")))?;
        // To see what it looks like when something is not allowed.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join(format!("Servers/{host}/logs")), std::fs::Permissions::from_mode(0o555))?;
    }
    let mut servers = Servers::load(dir.join("Settings/servers.json"));
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    for (color, (name, host, protocol, user, start, last)) in [
        ("Studio Nord", "studio-nord.example", Protocol::Sftp, "web", Some("/httpdocs"), Some(now)),
        ("Family photos", "photos.example.org", Protocol::Ftps, "anna", None, Some(now - 86400)),
        ("Old printer server", "192.168.1.20", Protocol::Ftp, "scan", None, None),
    ].into_iter().enumerate() {
        let server = Server { name: name.into(), host: host.into(), protocol, user: user.into(), start: start.map(str::to_string), color, last, ..Default::default() };
        servers.put(server).map_err(|e| std::io::Error::other(e.to_string()))?;
    }
    Ok(())
}
