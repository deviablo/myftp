#!/bin/bash
# Prints the text of a release, for the packages in dist/: release-notes.sh 1.0.0
set -e
cd "$(dirname "$0")/.."
DEB=$(basename dist/my-ftp_"$1"_*.deb) RPM=$(basename dist/my-ftp-"$1"-*.rpm)
CHANGES=$(awk -v v="## $1" '$0 == v { on = 1; next } /^## / { on = 0 } on' CHANGELOG.md)
[ -n "$CHANGES" ] || { echo "CHANGELOG.md says nothing about $1." >&2; exit 1; }
cat <<NOTES
A simple client for SFTP, FTPS and FTP: your PC on the left, the server on the right.
$CHANGES

## Installing

Download the package for your system, open a terminal in that folder and run:

\`\`\`sh
sudo apt install ./$DEB                             # Ubuntu 24.04, Debian 13 or later
sudo dnf install ./$RPM                          # Fedora 40 or later
sudo zypper install --allow-unsigned-rpm ./$RPM  # openSUSE
\`\`\`

Afterwards you find My FTP in the app menu. For 64-bit PCs (x86_64). The packages are not signed.

SHA-256:

\`\`\`
$(cd dist && sha256sum "$DEB" "$RPM")
\`\`\`
NOTES
