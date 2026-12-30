# My FTP

A simple FTP client for Linux: your PC on the left, the server on the right. It speaks SFTP, FTPS and FTP.

*Deutsche Fassung: [README.de.md](README.de.md)*

## Download

| Your system | File |
| --- | --- |
| Ubuntu, Linux Mint, Pop!_OS, Debian | **[Download .deb](https://github.com/deviablo/myftp/releases/download/v1.2.0/my-ftp_1.2.0_amd64.deb)** |
| Fedora, openSUSE | **[Download .rpm](https://github.com/deviablo/myftp/releases/download/v1.2.0/my-ftp-1.2.0-1.x86_64.rpm)** |

Not sure how to go on? See [Installing](#installing).

![Files on both sides](data/screenshots/server.png)

## What it does

- **Two halves:** drag files from one side to the other, or in from your file manager. On the same side, this moves them into another folder.
- **Compares folders:** shows what is new or has changed, and transfers only that. It never deletes anything.
- **Edits on the server:** opens a file in your own editor and uploads it whenever you save.
- **Finds the way by itself:** tries SFTP first, then FTPS. Unencrypted FTP is only used when you choose it.
- **Fast with many files:** transfers up to four files at the same time. Over SFTP, a server that also runs commands can take hundreds of small files as one archive and unpack it by itself. The app finds out and asks first.
- **Goes on after an interruption:** it reconnects and continues where it was, and starts over if the file has changed meanwhile.
- **Never leaves half a file:** an upload grows under a temporary name and takes the place of the old file only when it is complete. Servers that allow nothing else get the file directly.
- **Asks before it trusts:** a new SFTP server shows its fingerprint. If it changes later, the connection is refused. Certificates that nobody vouches for are never accepted silently.
- **Keeps passwords in the keyring** of your desktop, never in a file.
- **Copes with old servers:** listings made for people, file names that are not UTF-8, wrong addresses behind a router.

Languages: English, German, Spanish, French, Italian, Portuguese (Brazil).

## Installing

Requires GTK 4.14 and libadwaita 1.5, for example Ubuntu 24.04, Debian 13, Fedora 40 or later.

1. [Download](#download) the file for your system. It ends up in your `Downloads` folder.
2. Open the file with a double click and choose “Install”. If that does not work, open a terminal and run the command for your system:

```sh
sudo apt install ~/Downloads/my-ftp_1.2.0_amd64.deb         # Ubuntu, Linux Mint, Pop!_OS, Debian
sudo dnf install ~/Downloads/my-ftp-1.2.0-1.x86_64.rpm      # Fedora
sudo zypper install --allow-unsigned-rpm ~/Downloads/my-ftp-1.2.0-1.x86_64.rpm  # openSUSE
```

3. Open “My FTP” from the app menu.

All versions are on the [releases page](https://github.com/deviablo/myftp/releases), under “Assets”.

Made for GNOME. It follows the colours of other desktops as long as they are readable.

## Good to know

- **Double click** on a file copies it to the folder that is open on the other side.
- **Deleting** on the PC uses the trash. Servers have none, so the app asks first.
- **Links** are deleted themselves, never what they point to.
- **Keys:** `F2` renames, `Del` deletes, `F5` refreshes, `Ctrl+F` searches, `Ctrl+H` shows hidden files, `Ctrl+T` shows the transfers.

## Building

Requires Rust 1.95, a C compiler, GTK 4.14 and libadwaita 1.5 with their development files.

```sh
sudo apt install rustup build-essential libgtk-4-dev libadwaita-1-dev rpm
rustup default stable
tools/test.sh               # all tests
cargo run --release         # start
packaging/build.sh          # .deb and .rpm in dist/
```

To try it with made-up servers:

```sh
cargo run --release -- --demo /tmp/demo
```

The tests start their own SFTP, FTPS and FTP servers on this computer. They need no network and no setup.

| Folder | Content |
| --- | --- |
| `core` | Connections, listings and transfers. No user interface, fully testable. |
| `app` | User interface (GTK 4, libadwaita) |
| `app/languages` | Translations, one JSON file per language. The English text is the key. |
| `data` | Icon, launcher, description |
| `docs` | How the app works inside |
| `packaging` | Builds the packages |
| `tools` | Tests |

## Contributing

Bug reports, translations and pull requests are welcome, see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

My FTP is open source under the [MIT license](LICENSE): you may use, change and share it. Privacy: [PRIVACY.md](PRIVACY.md).
