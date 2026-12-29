//! Servers to try the app with: `cargo test -p ftp-core --test servers -- --ignored --nocapture`
//! User "anna", password "se/cret". They run until the test is stopped.
mod common;

use common::*;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs until it is stopped"]
async fn serve() {
    let place = Place::new();
    let root = place.server();
    std::fs::create_dir(root.join("folder")).unwrap();
    for (name, length) in [("page.html", 900), ("folder/inside.txt", 40), ("big.bin", 40_000_000)] {
        std::fs::write(root.join(name), content(length)).unwrap();
    }
    // Names that somebody could use to deceive.
    for name in ["<b>bold&amp;.txt", "line\nbreak.txt", "invoice\u{202e}fdp.sh", "-rf", "back\\slash.txt", "%2e%2e%2fescape", "$(touch pwned).txt", ".hidden", "ü ñ 漢字.txt", "evil.desktop"] {
        if let Err(e) = std::fs::write(root.join(name), name) { panic!("{name:?}: {e}") }
    }
    std::os::unix::fs::symlink("/etc/passwd", root.join("link-out")).unwrap();
    std::os::unix::fs::symlink(".", root.join("folder/loop")).unwrap();
    let sftp = sftp::start(sftp::Options::new(root.clone())).await;
    let (ftps, _) = modern_ftp::encrypted(root.clone(), &place.here(""), modern_ftp::Certificate { names: vec!["other.example"], expired: false }).await;
    let plain = old_ftp::start(old_ftp::Options::new(root.clone())).await;
    println!("sftp {sftp}\nftps {ftps}\nftp {plain}\nfolder {}", root.display());
    std::future::pending::<()>().await;
}
