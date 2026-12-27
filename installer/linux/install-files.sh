#!/bin/bash
# Puts the programs and everything that belongs to them into a folder, for all Linux packages.
#
# installer/linux/install-files.sh FOLDER_WITH_PROGRAMS FOLDER
set -euo pipefail
programs=$(realpath "$1") root=$(realpath -m "$2")
cd "$(dirname "$0")/../.."
id=io.github.MitchTravis0.GGBrowser
put() { install -D -m "$1" "$2" "$root/$3"; }
put 755 "$programs/ggb-app" usr/bin/ggbrowser
put 755 "$programs/ggb-service" usr/lib/ggbrowser/ggb-service
put 644 installer/linux/ggbrowser.service usr/lib/systemd/system/ggbrowser.service
put 644 installer/linux/$id.desktop usr/share/applications/$id.desktop
put 644 installer/linux/$id.metainfo.xml usr/share/metainfo/$id.metainfo.xml
put 644 assets/logo.svg usr/share/icons/hicolor/scalable/apps/$id.svg
put 644 assets/icon.png usr/share/icons/hicolor/256x256/apps/$id.png
