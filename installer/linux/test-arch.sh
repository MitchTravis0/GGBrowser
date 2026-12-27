#!/bin/bash
# Builds the Arch package from this checkout, and tries it in Docker on an encrypted Btrfs drive with a snapshot.
#
# As root, with cryptsetup and btrfs-progs: installer/linux/test-arch.sh
set -euxo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
clean() {
    set +e
    docker rm -f ggb-arch
    umount "$work/top"
    cryptsetup close ggb-arch
    rm -rf "$work"
}
trap clean EXIT

# Subvolumes for the system and the home folders, and a snapshot, as desktops based on Arch often have them.
truncate -s 1G "$work/image"
echo -n test > "$work/key"
cryptsetup luksFormat -q --type luks2 --pbkdf pbkdf2 --pbkdf-force-iterations 1000 "$work/image" "$work/key"
cryptsetup open --key-file "$work/key" "$work/image" ggb-arch
mkfs.btrfs -q /dev/mapper/ggb-arch
mkdir "$work/top"
mount /dev/mapper/ggb-arch "$work/top"
btrfs -q subvolume create "$work/top/@"
btrfs -q subvolume create "$work/top/@home"
mkdir "$work/top/@/home"
touch "$work/top/@/ggbsystem"
btrfs -q subvolume create "$work/top/@/.snapshots"
btrfs -q subvolume snapshot -r "$work/top/@" "$work/top/@/.snapshots/1"

docker run -d --name ggb-arch --privileged --cgroupns private --tmpfs /run --tmpfs /tmp -e container=docker \
    -v "$PWD:/checkout:ro" archlinux:base-devel /usr/lib/systemd/systemd
inside() { docker exec -i ggb-arch "$@"; }
inside bash -euxo pipefail <<'END'
    pacman -Syu --noconfirm --needed git > /dev/null
    mkdir -p /data
    mount -o noatime,compress=zstd,subvol=@ /dev/mapper/ggb-arch /data
    mount -o noatime,compress=zstd,subvol=@home /dev/mapper/ggb-arch /data/home
    chmod 755 /data /data/home

    useradd -m builder
    echo 'builder ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/builder
    git config --system --add safe.directory '*'
    git config --system user.name test
    git config --system user.email test@localhost
    git config --system init.defaultBranch main
    # As Omarchy has it.
    git config --system pull.rebase true
    cat > /home/builder/build.sh <<'BUILD'
        set -eux
        cd
        git init -q --bare origin
        git -C /checkout push -q ~/origin HEAD:refs/heads/main
        git clone -q origin clone
        cd clone/installer/linux/arch
        GGB_SOURCE=git+file://$HOME/origin makepkg -s --noconfirm
        ls -l ./*.pkg.tar.*
BUILD
    su builder -c 'bash ~/build.sh'
END
explain() {
    { set +x; } 2> /dev/null
    inside bash -c "pacman -S --noconfirm strace > /dev/null; bash /checkout/installer/linux/explain.sh" 2>&1
    exit 1
}
inside bash -euxo pipefail <<'END' || explain
    package=$(ls /home/builder/clone/installer/linux/arch/*.pkg.tar.*)
    # In the home folders, which are a subvolume of their own.
    GGB_INSTALL='pacman -U --noconfirm' GGB_REMOVE='pacman -R --noconfirm ggbrowser-git' GGB_PLACE=/data/home \
        bash /checkout/installer/linux/test-package.sh "$package"

    # The snapshot isn't searched, so the file is only found once.
    pacman -U --noconfirm "$package" > /dev/null
    sleep 3
    /usr/lib/ggbrowser/ggb-service status
    test "$(/usr/lib/ggbrowser/ggb-service search ggbsystem | sed -n 2p)" = /data/ggbsystem
    test "$(/usr/lib/ggbrowser/ggb-service search ggbsystem | head -1 | cut -d' ' -f1)" = 1

    # An update with the command that the app shows, after the recipe changed there too.
    before=$(pacman -Q ggbrowser-git)
    cat > /home/builder/update.sh <<'UPDATE'
        set -eux
        cd
        git clone -q origin newer
        cd newer
        sed -i 's/^pkgver=.*/pkgver=1/' installer/linux/arch/PKGBUILD
        git commit -qam 'Something newer'
        git push -q
        command=$(grep -oP '"\Kgit restore[^"]+' crates/app/src/updates.rs)
        cd ~/clone/installer/linux/arch
        test -z "$(git status --porcelain | grep -v PKGBUILD)"
        GGB_SOURCE=git+file://$HOME/origin bash -c "$command --noconfirm"
UPDATE
    su builder -c 'bash ~/update.sh'
    test "$(pacman -Q ggbrowser-git)" != "$before"
    test "$(cat /usr/lib/ggbrowser/package)" = arch-git
    sleep 3
    test "$(/usr/lib/ggbrowser/ggb-service search ggbsystem | head -1 | cut -d' ' -f1)" = 1

    # The window, with X11 and with a Wayland desktop like Hyprland.
    pacman -S --noconfirm --needed xorg-server-xvfb sway mesa > /dev/null
    cat > /home/builder/window.sh <<'WINDOW'
        set -eux
        timeout 60 xvfb-run -a ggbrowser --folder /usr --measure start
        export XDG_RUNTIME_DIR=/tmp/desktop
        mkdir -m 700 $XDG_RUNTIME_DIR
        echo 'output HEADLESS-1 resolution 1920x1080' > /tmp/sway.txt
        WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c /tmp/sway.txt &
        sleep 3
        unset DISPLAY
        WAYLAND_DISPLAY=$(basename $XDG_RUNTIME_DIR/wayland-?) timeout 60 ggbrowser --folder /usr --measure start
        kill %1
WINDOW
    su builder -c 'bash ~/window.sh'
END
