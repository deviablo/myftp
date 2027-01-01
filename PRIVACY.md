# Privacy

*Deutsche Fassung: [PRIVACY.de.md](PRIVACY.de.md)*

My FTP connects only to the servers you enter, and to GitHub when you choose “Check for updates”.

- There is no account, no advertising and no usage statistics.
- “Check for updates” asks github.com for the number of the newest version. As with every website, GitHub sees your IP address. Nothing is downloaded or installed, and the app never asks by itself.
- Passwords are stored in the keyring of your desktop. Without a keyring the app does not store them and asks every time.
- `~/.local/share/my-ftp` holds your servers (name, address, port, user name, path of the key file, start folder, last visit), the keys and certificates you accepted, and copies of files while you edit them.
- Changes that did not reach the server are moved to the folder “My FTP” in your documents, so that they are not lost.
- `~/.ssh/known_hosts` is read to recognize servers you already know. It is never changed.
- With plain FTP, everybody on the way can read your password and files. The app uses it only if you choose it.
- Removing a server deletes its password too. Uninstalling the app does not delete the folder and the keyring entries.
