#!/bin/bash
# Tests on Linux that need root, on a drive in a temporary file. GGB_KIND is ext4 or btrfs. Changes nothing else.
#
# Build first, as yourself: cargo test --no-run -p ggb-platform -p ggb-service
# Then, as root: scripts/linux-tests.sh TEST_PROGRAM --ignored --test-threads 1
set -eu
work=$(mktemp -d /var/tmp/ggb-test.XXXXXX)
clean() {
    cd /
    for mounted in "$work/a/drive/covered" "$work/a/drive/home" "$work/a/drive"; do
        mountpoint -q "$mounted" && umount "$mounted"
    done
    rm -r --one-file-system "$work"
}
trap clean EXIT
truncate -s "${GGB_SIZE:-1G}" "$work/image"
chmod 755 "$work"
mkdir -p "$work/a/drive"
export GGB_KIND="${GGB_KIND:-ext4}"
if [ "$GGB_KIND" = btrfs ]; then
    # Like most desktops do it: the system and the home folders are subvolumes.
    mkfs.btrfs -q "$work/image"
    mount -o loop "$work/image" "$work/a/drive"
    btrfs -q subvolume create "$work/a/drive/@"
    btrfs -q subvolume create "$work/a/drive/@home"
    mkdir "$work/a/drive/@/home"
    device=$(findmnt -n -o SOURCE "$work/a/drive")
    # Stays in use, so that the device lasts until the next mount.
    exec 9<"$device"
    umount "$work/a/drive"
    mount -o subvol=@ "$device" "$work/a/drive"
    mount -o subvol=@home "$device" "$work/a/drive/home"
    exec 9<&-
else
    mkfs.ext4 -q -F -N "${GGB_FILES:-200000}" "$work/image"
    mount -o loop "$work/image" "$work/a/drive"
fi
# Files that nobody can see, because something else is mounted over them.
mkdir "$work/a/drive/covered"
touch "$work/a/drive/covered/nobody sees this"
mount -t tmpfs tmpfs "$work/a/drive/covered"
touch "$work/a/drive/covered/on another drive"
export GGB_LINUX_DRIVE="$work/a/drive"
"$@"
