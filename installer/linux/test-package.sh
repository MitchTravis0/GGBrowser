#!/bin/bash
# Installs a package, tries it, and removes it again. As root, and only on a system that may be changed.
#
# installer/linux/test-package.sh PACKAGE
#
# GGB_INSTALL and GGB_REMOVE are the commands for that, for apt and dpkg by default. GGB_PLACE is a folder on a
# drive that can be searched.
set -euxo pipefail
service=/usr/lib/ggbrowser/ggb-service
install() { ${GGB_INSTALL:-apt-get install -y --reinstall} "$1" > /dev/null; }
ready() {
    { set +x; } 2> /dev/null
    # Reading a big drive for the first time can take minutes.
    for try in $(seq 1200); do
        # Every drive, because a small one is ready long before the one with the system.
        if states=$($service status 2> /dev/null) && [ -n "$states" ] && ! grep -qv "Ready$" <<< "$states"; then
            echo "ready after $((try / 2)) s"
            progress
            journalctl --no-pager -o cat -u ggbrowser | grep ' ready, '
            set -x
            return
        fi
        ! grep -q "Failed$" <<< "$states" || break
        # Whether it goes on, or is stuck.
        [ $((try % 60)) != 0 ] || progress
        sleep .5
    done
    $service status || true
    journalctl --no-pager -u ggbrowser
    return 1
}
progress() {
    local id
    id=$(systemctl show -P MainPID ggbrowser)
    echo "$(grep read_bytes "/proc/$id/io"), $(grep VmHWM "/proc/$id/status"), processor $(ps -o cputimes= -p "$id") s"
}
# Bash goes on after a failed line that starts with an exclamation mark, but not after this.
not() { ! "$@"; }
found() { $service search "$1" | head -1 | cut -d' ' -f1; }
place=${GGB_PLACE:-/srv}
mkdir -m 755 "$place/ggb-test"
mkdir -m 700 "$place/ggb-test/private"
touch "$place/ggb-test/private/ggbcheck one"

install "$1"
ready
test "$(systemctl is-enabled ggbrowser)" = enabled
test "$(found ggbcheck)" = 1
test "$(setpriv --reuid 65534 --regid 65534 --clear-groups $service search ggbcheck | head -1 | cut -d' ' -f1)" = 0
touch "$place/ggb-test/ggbcheck two"
sleep 2
test "$(found ggbcheck)" = 2
test "$(stat -c %a:%U /var/cache/ggbrowser)" = 700:root
test "$(systemctl show -P NRestarts ggbrowser)" = 0

# An update starts the new version, unless the service was turned off.
before=$(systemctl show -P MainPID ggbrowser)
install "$1"
ready
test "$(systemctl show -P MainPID ggbrowser)" != "$before"
systemctl disable --now ggbrowser
install "$1"
not systemctl is-active ggbrowser
not systemctl is-enabled ggbrowser
systemctl enable --now ggbrowser
ready

${GGB_REMOVE:-dpkg --purge ggbrowser}
rm -r "$place/ggb-test"
not systemctl is-active ggbrowser
not pgrep -x ggb-service
for left in /var/cache/ggbrowser /run/ggbrowser /usr/lib/ggbrowser /etc/systemd/system/multi-user.target.wants/ggbrowser.service; do
    test ! -e "$left"
    test ! -L "$left"
done
