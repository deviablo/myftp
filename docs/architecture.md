# How My FTP works

The project has two parts. `core` talks to servers and knows no user interface. `app` is the GTK window around it. The window never waits for the network: everything in `core` runs on threads of its own.

## Modules

| File | Purpose |
| --- | --- |
| `core/src/remote.rs` | The `Remote` trait: everything the rest needs from a server. A new protocol only has to implement this. |
| `core/src/sftp.rs`, `ftp.rs` | SFTP, and FTP with or without encryption, including old listings |
| `core/src/connect.rs` | Signs in, and finds out which protocol a server speaks |
| `core/src/tls.rs`, `trust.rs` | Checks certificates and keys, and remembers what the user accepted |
| `core/src/browser.rs` | The connection for looking around. Reconnects when it was lost. |
| `core/src/transfer.rs` | Moves one file |
| `core/src/queue.rs` | Moves whole selections, asks about files that exist, tries again |
| `core/src/tree.rs` | Walks through folders: listing, deleting |
| `core/src/edit.rs` | Copies of files that are open in an editor |
| `core/src/names.rs`, `path.rs` | Names that are not UTF-8, paths on the server |
| `core/src/servers.rs`, `secrets.rs` | The list of servers, and their passwords in the keyring |
| `core/src/pretend.rs` | A server that is only a folder, for `--demo` |
| `app/src/ui/mod.rs` | The window: connecting, questions, shutting down |
| `app/src/ui/home.rs`, `form.rs`, `server.rs`, `pane.rs`, `transfers.rs` | The pages. `pane.rs` is one half of a server's page. |
| `app/src/text.rs` | What people read about errors, sizes and dates |
| `app/src/l10n.rs` | Translations |
| `app/src/art.rs` | The pictures |

## Rules that keep files safe

- **Uploads:** a new version is written under a temporary name next to the old one and renamed when its size is right. The file is only written directly if the server forbids anything else.
- **Downloads** work the same way on the PC. They never follow a link that somebody has put in the place.
- **Resuming** starts at the last byte the server has confirmed, and only if size and time of the source are still the same. Otherwise it begins again.
- **Deleting** looks at each folder again right before it is emptied. Links are deleted, not followed.
- **Editing:** before each upload the app compares the file on the server with what it was. If somebody else has changed it, it asks. Changes that cannot be uploaded are never deleted: they are moved to the folder “My FTP” in the documents, also after a crash.
- **Names from a server** are never used as a path. A name with a slash, `..` or an empty one is refused.

## Rules that keep passwords safe

- A password is sent only after the server has shown a known key, a valid certificate, or one the user has accepted. The only exception is plain FTP, which the user has to choose.
- “Automatic” never falls back to a connection without encryption, and a server that once spoke SFTP or FTPS is not asked for anything else.
- A changed key is an error, not a question.
- The entry in the keyring contains the address. A changed address therefore never gets the old password.
- Text from a server is shown without control characters and is cut if it is long. Programs from a server cannot be opened with “Edit”.

## Known limits

- An FTP server that hides that a folder is a link, and refuses requests without saying why, cannot be seen through. Deleting such a folder could empty its target.
- FTP has no checksums. After a transfer the app compares the sizes.
- Passwords are not wiped from memory after use.
