# Privacy

My FTP connects only to the servers you enter.

- There is no account, no advertising and no usage statistics. The app does not look for updates.
- Passwords are stored in the keyring of your desktop. Without a keyring the app does not store them and asks every time.
- `~/.local/share/my-ftp` holds your servers (name, address, port, user name, path of the key file, start folder, last visit), the keys and certificates you accepted, and copies of files while you edit them.
- Changes that did not reach the server are moved to the folder “My FTP” in your documents, so that they are not lost.
- `~/.ssh/known_hosts` is read to recognize servers you already know. It is never changed.
- With plain FTP, everybody on the way can read your password and files. The app uses it only if you choose it.
- Removing a server deletes its password too. Uninstalling the app does not delete the folder and the keyring entries.

## Datenschutz (Deutsch)

My FTP verbindet sich nur mit den Servern, die du einträgst.

- Es gibt kein Konto, keine Werbung und keine Nutzungsstatistik. Die App sucht nicht nach Updates.
- Passwörter liegen im Schlüsselbund deines Desktops. Ohne Schlüsselbund speichert die App sie nicht und fragt jedes Mal.
- In `~/.local/share/my-ftp` liegen deine Server (Name, Adresse, Port, Benutzername, Pfad der Schlüsseldatei, Startordner, letzter Besuch), die Schlüssel und Zertifikate, die du angenommen hast, und Kopien von Dateien, solange du sie bearbeitest.
- Änderungen, die nicht auf dem Server ankamen, legt die App in den Ordner „My FTP“ in deinen Dokumenten, damit sie nicht verloren gehen.
- `~/.ssh/known_hosts` wird gelesen, um bekannte Server zu erkennen. Die App ändert die Datei nie.
- Bei einfachem FTP kann unterwegs jeder dein Passwort und deine Dateien mitlesen. Die App nutzt es nur, wenn du es auswählst.
- Entfernst du einen Server, wird auch sein Passwort gelöscht. Beim Deinstallieren der App bleiben der Ordner und die Einträge im Schlüsselbund erhalten.
