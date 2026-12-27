#!/bin/bash
# Makes the package for Debian, Ubuntu and their relatives from programs that are built already.
#
# build-deb.sh FOLDER_WITH_PROGRAMS THIRD-PARTY.txt OUT_FOLDER
#
# It only runs on systems that are at least as new as the one that the programs were built on, so releases are
# built on Ubuntu 22.04. GGB_ANY_GLIBC=1 allows others, for tests.
set -euo pipefail
programs=$(realpath "$1") licences=$(realpath "$2") out=$(realpath "$3")
cd "$(dirname "$0")/../.."
id=io.github.MitchTravis0.GGBrowser
version=${GGB_VERSION:-$(grep -m1 -oP '^version = "\K[^"]+' Cargo.toml)}
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct 2> /dev/null || date +%s)}

needed=$(objdump -T "$programs/ggb-app" "$programs/ggb-service" | grep -oP 'GLIBC_\K[0-9.]+' | sort -Vu | tail -1)
if [ "$(printf '%s\n' "$needed" 2.35 | sort -V | tail -1)" != 2.35 ]; then
    [ "${GGB_ANY_GLIBC:-}" = 1 ] || { echo "these programs need glibc $needed, so build them on Ubuntu 22.04" >&2; exit 1; }
else
    needed=2.35
fi

root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
put() { install -D -m "$1" "$2" "$root/$3"; }
put 755 "$programs/ggb-app" usr/bin/ggbrowser
put 755 "$programs/ggb-service" usr/lib/ggbrowser/ggb-service
strip --strip-unneeded "$root/usr/bin/ggbrowser" "$root/usr/lib/ggbrowser/ggb-service"
put 644 installer/linux/ggbrowser.service usr/lib/systemd/system/ggbrowser.service
put 644 installer/linux/$id.desktop usr/share/applications/$id.desktop
put 644 installer/linux/$id.metainfo.xml usr/share/metainfo/$id.metainfo.xml
put 644 assets/logo.svg usr/share/icons/hicolor/scalable/apps/$id.svg
put 644 assets/icon.png usr/share/icons/hicolor/256x256/apps/$id.png
put 644 LICENSE usr/share/doc/ggbrowser/copyright
put 644 "$licences" usr/share/doc/ggbrowser/THIRD-PARTY.txt
gzip -9n "$root/usr/share/doc/ggbrowser/THIRD-PARTY.txt"
# Folders keep the rights that this account gives new ones otherwise.
find "$root" -type d -exec chmod 755 {} +
size=$(du -sk --apparent-size "$root" | cut -f1)
for script in postinst prerm postrm; do put 755 installer/linux/$script DEBIAN/$script; done
# After the line with libgcc are those that the window loads by name when it starts.
cat > "$root/DEBIAN/control" << END
Package: ggbrowser
Version: $version
Architecture: amd64
Maintainer: GGBrowser contributors <48498061+MitchTravis0@users.noreply.github.com>
Installed-Size: $size
Depends: libc6 (>= $needed), libfontconfig1, libgcc-s1,
 libegl1, libgl1, libwayland-client0, libwayland-egl1, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon0,
 libxkbcommon-x11-0, libxrender1, xdg-utils
Section: utils
Priority: optional
Homepage: https://github.com/MitchTravis0/GGBrowser
Description: file browser where search is instant
 Finds files by name as you type, and browses folders with tabs, a preview
 and two folders side by side.
 .
 A small service lists the names, sizes and dates of the files on built-in
 ext4 and Btrfs drives. It never reads what is in them, and each person only
 finds names in folders that they are allowed to look into.
END
find "$root" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
mkdir -p "$out"
# Debian 12 can't read every newer way of packing.
dpkg-deb --root-owner-group -Zxz --build "$root" "$out/ggbrowser_${version}_amd64.deb"
