# Datenschutz

*English version: [PRIVACY.md](PRIVACY.md)*

My FTP verbindet sich nur mit den Servern, die du einträgst, und mit GitHub, wenn du „Auf Updates prüfen“ wählst.

- Es gibt kein Konto, keine Werbung und keine Nutzungsstatistik.
- „Auf Updates prüfen“ fragt github.com nach der Nummer der neuesten Version. Wie bei jeder Website sieht GitHub dabei deine IP-Adresse. Es wird nichts heruntergeladen oder installiert, und die App fragt nie von selbst.
- Passwörter liegen im Schlüsselbund deines Desktops. Ohne Schlüsselbund speichert die App sie nicht und fragt jedes Mal.
- In `~/.local/share/my-ftp` liegen deine Server (Name, Adresse, Port, Benutzername, Pfad der Schlüsseldatei, Startordner, letzter Besuch), die Schlüssel und Zertifikate, die du angenommen hast, und Kopien von Dateien, solange du sie bearbeitest.
- Änderungen, die nicht auf dem Server ankamen, legt die App in den Ordner „My FTP“ in deinen Dokumenten, damit sie nicht verloren gehen.
- `~/.ssh/known_hosts` wird gelesen, um bekannte Server zu erkennen. Die App ändert die Datei nie.
- Bei einfachem FTP kann unterwegs jeder dein Passwort und deine Dateien mitlesen. Die App nutzt es nur, wenn du es auswählst.
- Entfernst du einen Server, wird auch sein Passwort gelöscht. Beim Deinstallieren der App bleiben der Ordner und die Einträge im Schlüsselbund erhalten.
