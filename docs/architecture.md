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
| `core/src/queue.rs` | Moves whole selections over several connections, asks about files that exist, tries again |
| `core/src/pack.rs` | Sends many small files as an archive that the server unpacks |
| `core/src/update.rs` | Asks GitHub for the newest version |
| `core/src/tree.rs` | Walks through folders: listing, deleting |
| `core/src/edit.rs` | Copies of files that are open in an editor |
| `core/src/names.rs`, `path.rs` | Names that are not UTF-8, paths on the server |
| `core/src/servers.rs`, `secrets.rs` | The list of servers, and their passwords in the keyring |
| `core/src/pretend.rs` | A server that is only a folder, for `--demo` |
| `app/src/ui/mod.rs` | The window: connecting, questions, shutting down |
| `app/src/ui/home.rs`, `form.rs`, `server.rs`, `pane.rs`, `transfers.rs`, `compare.rs` | The pages, and comparing two folders. `pane.rs` is one half of a server's page. |
| `app/src/text.rs` | What people read about errors, sizes and dates |
| `app/src/l10n.rs` | Translations |
| `app/src/art.rs` | The pictures |

## Rules that keep files safe

- **Uploads:** a new version is written under a temporary name next to the old one and renamed when its size is right. The file is only written directly if the server forbids anything else.
- **Downloads** work the same way on the PC. They never follow a link that somebody has put in the place.
- **Resuming** starts at the last byte the server has confirmed, and only if size and time of the source are still the same. Otherwise it begins again.
- **Several at once:** each connection has its own file, and two files for the same place come one after the other. Further connections sign in one at a time and before they take on a file, so a server that refuses them costs nothing.
- **Archives** are never stored. They are unpacked while they arrive, into a hidden folder that only the user can read, with numbers instead of names. When all sizes are right, each file moves to its place in one step. What does not work goes the usual way.
- **Deleting** looks at each folder again right before it is emptied. Links are deleted, not followed. Over SFTP many files go at once on one connection; if there is a lot to do, up to three more connections help. The first error stops all of them.
- **Comparing** goes by size and time. Transfers therefore keep the time of a file if the server allows it. What is newer on the other side is shown but not ticked, and nothing is ever deleted. If a server only tells rough times without a zone, a file rather counts as changed once too often.
- **Moving** never replaces anything: what has a namesake in the other folder stays where it is.
- **Editing:** before each upload the app compares the file on the server with what it was. If somebody else has changed it, it asks. Changes that cannot be uploaded are never deleted: they are moved to the folder “My FTP” in the documents, also after a crash.
- **Names from a server** are never used as a path. A name with a slash, `..` or an empty one is refused.

## Rules that keep passwords safe

- A password is sent only after the server has shown a known key, a valid certificate, or one the user has accepted. The only exception is plain FTP, which the user has to choose.
- “Automatic” never falls back to a connection without encryption, and a server that once spoke SFTP or FTPS is not asked for anything else.
- A changed key is an error, not a question.
- The entry in the keyring contains the address. A changed address therefore never gets the old password.
- Text from a server is shown without control characters and is cut if it is long. Programs from a server cannot be opened with “Edit”.

## Commands on the server

There is a single one: `tar -xof - -C 'FOLDER'`, for archives. The folder is quoted, and no name of a file is ever part of it. It only runs when at least 100 small files are uploaded over SFTP: first with one tiny file, to see whether it works, and then only if the user agrees.

## Known limits

- Files that arrive in an archive belong to the group of the folder the upload went to, even if a folder further down passes on another group.
- An FTP server that hides that a folder is a link, and refuses requests without saying why, cannot be seen through. Deleting such a folder could empty its target.
- FTP has no checksums. After a transfer the app compares the sizes.
- Passwords are not wiped from memory after use.
