#!/bin/bash
# Builds dist/*.deb and dist/*.rpm. Needs cargo, python3, libgtk-4-dev, libadwaita-1-dev, dpkg-deb and rpmbuild.
# Build on the oldest system the packages should run on: they need at least its C library.
set -euo pipefail
cd "$(dirname "$0")/.."
ID=io.github.deviablo.myftp
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
MACHINE=$(uname -m); case $MACHINE in x86_64) ARCH=amd64;; aarch64) ARCH=arm64;; *) echo "unknown machine $MACHINE"; exit 1;; esac
umask 022
# Otherwise the program would contain the home folder of whoever builds it.
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/build" CFLAGS="${CFLAGS:-} -ffile-prefix-map=$HOME=/build"
cargo build --release --locked -p my-ftp
BIN=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/release/my-ftp
rm -rf dist; mkdir dist
WORK=$(mktemp -d); trap 'rm -rf "$WORK"' EXIT
ROOT=$WORK/root

install -Dm755 "$BIN" "$ROOT/usr/bin/my-ftp"
install -Dm644 data/$ID.desktop -t "$ROOT/usr/share/applications"
install -Dm644 data/$ID.metainfo.xml -t "$ROOT/usr/share/metainfo"
install -Dm644 data/icons/$ID.svg -t "$ROOT/usr/share/icons/hicolor/scalable/apps"
install -Dm644 data/icons/$ID-symbolic.svg -t "$ROOT/usr/share/icons/hicolor/symbolic/apps"
install -Dm644 data/my-ftp.1 -t "$ROOT/usr/share/man/man1"; gzip -9n "$ROOT/usr/share/man/man1/my-ftp.1"
packaging/licenses.py > "$WORK/THIRD-PARTY"

# ---- .rpm
mkdir -p "$WORK/rpm"
cat > "$WORK/my-ftp.spec" <<SPEC
Name: my-ftp
Version: $VERSION
Release: 1
Summary: Move files between your PC and your server
License: MIT
URL: https://github.com/deviablo/myftp
Requires: (gtk4 >= 4.14 or libgtk-4-1 >= 4.14)
Requires: (libadwaita >= 1.5 or libadwaita-1-0 >= 1.5)
Recommends: ca-certificates
%description
A simple client for SFTP, FTPS and FTP. Your PC is on the left, the server on
the right. Finds the encrypted connection by itself, goes on after an
interruption and keeps passwords in the keyring of your desktop.
%install
cp -a $ROOT/. %{buildroot}
install -Dm644 $PWD/LICENSE %{buildroot}/usr/share/licenses/my-ftp/LICENSE
install -Dm644 $WORK/THIRD-PARTY %{buildroot}/usr/share/licenses/my-ftp/THIRD-PARTY
%files
/usr/bin/my-ftp
/usr/share/applications/$ID.desktop
/usr/share/metainfo/$ID.metainfo.xml
/usr/share/icons/hicolor/*/apps/*
/usr/share/man/man1/my-ftp.1.gz
%license /usr/share/licenses/my-ftp
SPEC
rpmbuild -bb --quiet --target "$MACHINE" --define "_topdir $WORK/rpm" --define "_rpmdir $PWD/dist" --define "_rpmfilename %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm" --define "_build_id_links none" --define "debug_package %{nil}" "$WORK/my-ftp.spec"

# ---- .deb
DOC=$ROOT/usr/share/doc/my-ftp
mkdir -p "$DOC" "$ROOT/DEBIAN"
gzip -9n < "$WORK/THIRD-PARTY" > "$DOC/third-party-licenses.gz"
{ printf 'Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/\nUpstream-Name: My FTP\nSource: https://github.com/deviablo/myftp\n\nFiles: *\nCopyright: 2026 My FTP contributors\nLicense: Expat\n'; tail -n +5 LICENSE | sed 's/^$/./; s/^/ /'; } > "$DOC/copyright"
printf 'my-ftp (%s) stable; urgency=medium\n\n  * See https://github.com/deviablo/myftp/releases\n\n -- Deviablo <noreply@github.com>  %s\n' "$VERSION" "$(date -R -d 2026-12-30)" | gzip -9n > "$DOC/changelog.gz"
GLIBC=$(objdump -T "$BIN" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -1)
cat > "$ROOT/DEBIAN/control" <<CONTROL
Package: my-ftp
Version: $VERSION
Architecture: $ARCH
Maintainer: Deviablo <noreply@github.com>
Installed-Size: $(du -sk --exclude=DEBIAN "$ROOT" | cut -f1)
Depends: libc6 (>= $GLIBC), libgcc-s1, libgtk-4-1 (>= 4.14), libadwaita-1-0 (>= 1.5)
Recommends: ca-certificates, gnome-keyring | kwalletmanager
Section: net
Priority: optional
Homepage: https://github.com/deviablo/myftp
Description: Move files between your PC and your server
 A simple client for SFTP, FTPS and FTP. Your PC is on the left, the server on
 the right. Finds the encrypted connection by itself, goes on after an
 interruption and keeps passwords in the keyring of your desktop.
CONTROL
(cd "$ROOT" && find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums)
dpkg-deb --root-owner-group -Zxz --build "$ROOT" "dist/my-ftp_${VERSION}_$ARCH.deb" >/dev/null
ls -l dist
