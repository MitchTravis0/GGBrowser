#!/bin/bash
# Installs a package on fresh systems in Docker, and opens the window there.
#
# installer/linux/test-systems.sh PACKAGE
set -euo pipefail
package=$(realpath "$1")
for system in ubuntu:22.04 ubuntu:24.04 debian:12 debian:13; do
    echo "== $system"
    docker run --rm -v "$package:/ggbrowser.deb:ro" "$system" bash -euc '
        export DEBIAN_FRONTEND=noninteractive
        apt-get -qq update
        apt-get -qq install -y --no-install-recommends /ggbrowser.deb > /dev/null
        # These are loaded by name, so nothing else would notice that one is missing.
        for library in libEGL.so.1 libGL.so.1 libX11.so.6 libX11-xcb.so.1 libXcursor.so.1 libXi.so.6 libXrender.so.1 \
            libwayland-client.so.0 libwayland-egl.so.1 libxkbcommon.so.0 libxkbcommon-x11.so.0; do
            ldconfig -p | grep -q "$library" || { echo "$library is missing"; exit 1; }
        done
        apt-get -qq install -y --no-install-recommends systemd xvfb xauth libgl1-mesa-dri desktop-file-utils > /dev/null
        desktop-file-validate /usr/share/applications/*GGBrowser.desktop
        # It also complains about units that are not ours, and about names that an older version does not know.
        systemd-analyze verify /usr/lib/systemd/system/ggbrowser.service 2>&1 | grep ggbrowser || true
        timeout 60 xvfb-run -a ggbrowser --folder /usr --measure start
        dpkg --purge ggbrowser > /dev/null'
done
