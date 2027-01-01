# My FTP

Ein einfacher FTP-Client für Linux: links dein PC, rechts der Server. Er spricht SFTP, FTPS und FTP.

*English version: [README.md](README.md)*

## Herunterladen

| Dein System | Datei |
| --- | --- |
| Ubuntu, Linux Mint, Pop!_OS, Debian | **[.deb herunterladen](https://github.com/deviablo/myftp/releases/download/v1.2.0/my-ftp_1.2.0_amd64.deb)** |
| Fedora, openSUSE | **[.rpm herunterladen](https://github.com/deviablo/myftp/releases/download/v1.2.0/my-ftp-1.2.0-1.x86_64.rpm)** |

Unsicher, wie es weitergeht? Siehe [Installieren](#installieren).

![Dateien auf beiden Seiten](data/screenshots/server.de.png)

## Was er kann

- **Zwei Hälften:** Zieh Dateien von einer Seite auf die andere oder aus dem Dateimanager herein. Auf derselben Seite verschiebst du sie so in einen anderen Ordner.
- **Gleicht Ordner ab:** Zeigt, was neu ist oder sich geändert hat, und überträgt nur das. Gelöscht wird dabei nie etwas.
- **Auf dem Server bearbeiten:** Öffnet eine Datei in deinem eigenen Editor und lädt sie bei jedem Speichern hoch.
- **Findet den Weg selbst:** Versucht zuerst SFTP, dann FTPS. Unverschlüsseltes FTP gibt es nur, wenn du es auswählst.
- **Schnell bei vielen Dateien:** Überträgt bis zu vier Dateien gleichzeitig. Über SFTP kann ein Server, der auch Befehle ausführt, Hunderte kleine Dateien als ein Archiv annehmen und selbst entpacken. Die App findet das heraus und fragt vorher.
- **Macht nach einer Unterbrechung weiter:** Verbindet sich neu und setzt dort fort, wo er war. Hat sich die Datei inzwischen geändert, fängt er von vorn an.
- **Hinterlässt keine halben Dateien:** Eine Datei wächst unter einem vorläufigen Namen und ersetzt die alte erst, wenn sie vollständig ist. Nur Server, die das nicht erlauben, bekommen die Datei direkt.
- **Fragt, bevor er vertraut:** Ein neuer SFTP-Server zeigt seinen Fingerabdruck. Ändert der sich später, wird die Verbindung abgelehnt. Zertifikate, für die niemand bürgt, werden nie stillschweigend angenommen.
- **Bewahrt Passwörter im Schlüsselbund** deines Desktops auf, nie in einer Datei.
- **Kommt mit alten Servern zurecht:** Listen für Menschen, Dateinamen ohne UTF-8, falsche Adressen hinter einem Router.

Sprachen: Deutsch, Englisch, Spanisch, Französisch, Italienisch, Portugiesisch (Brasilien).

## Installieren

Nötig sind GTK 4.14 und libadwaita 1.5, zum Beispiel ab Ubuntu 24.04, Debian 13 oder Fedora 40.

1. [Lade die Datei für dein System herunter](#herunterladen). Sie landet im Ordner `Downloads`.
2. Öffne die Datei mit einem Doppelklick und wähle „Installieren“. Klappt das nicht, öffne ein Terminal und gib den Befehl für dein System ein:

```sh
sudo apt install ~/Downloads/my-ftp_1.2.0_amd64.deb         # Ubuntu, Linux Mint, Pop!_OS, Debian
sudo dnf install ~/Downloads/my-ftp-1.2.0-1.x86_64.rpm      # Fedora
sudo zypper install --allow-unsigned-rpm ~/Downloads/my-ftp-1.2.0-1.x86_64.rpm  # openSUSE
```

3. Öffne „My FTP“ über das App-Menü.

Alle Versionen stehen auf der [Seite mit den Veröffentlichungen](https://github.com/deviablo/myftp/releases), unter „Assets“.

## Gut zu wissen

- **Doppelklick** auf eine Datei kopiert sie in den Ordner, der auf der anderen Seite offen ist.
- **Löschen** auf dem PC legt Dateien in den Papierkorb. Server haben keinen, darum fragt die App dort vorher.
- **Verknüpfungen** werden selbst gelöscht, nie ihr Ziel.
- **Tasten:** `F2` benennt um, `Entf` löscht, `F5` aktualisiert, `Strg+F` sucht, `Strg+H` zeigt versteckte Dateien, `Strg+T` zeigt die Übertragungen.

Wie man die App selbst baut und mithilft, steht in der [englischen Fassung](README.md#building).

## Lizenz

My FTP ist Open Source unter der [MIT-Lizenz](LICENSE): Du darfst es benutzen, verändern und weitergeben. Datenschutz: [PRIVACY.de.md](PRIVACY.de.md).
