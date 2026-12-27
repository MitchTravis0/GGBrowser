<h1><img src="assets/logo.svg" width="40" alt=""> GGBrowser</h1>

A file browser for Windows and Linux where search is instant and is the main way to get around. Free and open source.

**Early days:** this is version 0.1, and hardly anyone has used it yet. Try file actions on unimportant files first, and keep backups.

## What it does

- **Finds files as you type**, by name, on all built-in NTFS drives, and on ext4 and Btrfs on Linux. On a PC with 4 million files, answers take a fraction of a second.
- **Filters:** `ext:pdf,docx`, `size:>10m`, `date:2024`, `under:"C:\My Files"`.
- **Browses** with tabs, two folders side by side, a preview, a picture grid, pinned folders and drives.
- **Works on files:** copy, move, rename, new folder, Recycle Bin and dragging, also to and from Explorer, with undo where that is possible.
- **Works from the keyboard.** Ctrl+K lists every action.
- **Stays on your PC:** no account, no telemetry. It only goes online to look for updates, and only if you allow that.

## Install

Download `GGBrowser-Setup.exe` from [Releases](https://github.com/MitchTravis0/GGBrowser/releases). It needs 64-bit Windows 10 (1809) or 11 and an administrator, because the search service reads the drives' file tables.

The files **aren't signed yet**, so Windows says "unknown publisher" and may show "Windows protected your PC". Each release lists a SHA-256 checksum to compare:

```powershell
Get-FileHash GGBrowser-Setup.exe
```

To remove it, use Windows' list of installed apps. That also removes the search service and its lists of files. Your settings stay in `%LOCALAPPDATA%\GGBrowser`.

### Linux

The next version, 0.2, will come with a `.deb` package for 64-bit PCs with Ubuntu 22.04, Mint 21, Pop!_OS 22.04, Debian 12 or newer:

```sh
sudo apt install ./ggbrowser_*_amd64.deb
```

This also starts the search service. `sudo systemctl disable --now ggbrowser` turns it off, also for later versions. `sudo apt remove ggbrowser` removes everything except your settings. It doesn't look for updates by itself yet.

On Arch Linux and systems based on it, such as Omarchy, build the newest state as a package. This needs `git` and `base-devel`, and takes a few minutes:

```sh
git clone https://github.com/MitchTravis0/GGBrowser
cd GGBrowser/installer/linux/arch
makepkg -si
```

`sudo pacman -R ggbrowser-git` removes it.

## Updates

The first start asks once whether to turn on automatic updates. Then GGBrowser asks GitHub once a day for the newest version, and tells you if there is one. Installing it takes one click and the permission that Windows asks for. If you say no, it never goes online by itself, and **Check for updates** in Ctrl+K looks when you want. You can change your mind there too.

It sends nothing about you or your files, but as with any website, GitHub sees your internet address. The app only installs what is signed with the project's own key, and only newer versions. The search service never goes online.

## How search works

A small service lists the names, sizes and dates of the files on your drives and follows changes. It never reads what is in your files. The lists are kept in a folder that only the system and administrators can open, and each person on the PC only finds names in folders that they are allowed to look into.

You can leave the service out. Then GGBrowser still browses, and searches inside the open folder, only slower.

## Limits

- Fast search covers built-in NTFS drives. Others, such as most USB sticks, are searched folder by folder.
- On Linux, fast search covers built-in ext4 and Btrfs drives. What is in Btrfs snapshots is left out. It was only tried on a few systems.
- Not tested yet: network drives, OneDrive files that aren't on the PC, and PCs with several people signed in.

## Build it

You need Rust 1.100 or newer and, on Windows, the Visual Studio Build Tools with the Windows SDK.

```powershell
cargo run --release -p ggb-app
```

`installer/build.ps1` makes the setup file with [Inno Setup](https://jrsoftware.org/isinfo.php) 7. `installer/linux/build.sh` makes the Linux package with Docker. [`installer/README.md`](installer/README.md) says how releases are made.

[`file-actions.md`](file-actions.md) says what happens to your files when you copy, move, rename or delete them.

## Security

Please report security problems [privately](https://github.com/MitchTravis0/GGBrowser/security/advisories/new), not as a public issue.

## License

[Apache License 2.0](LICENSE). The setup file also contains other people's work; their licences are in `THIRD-PARTY.txt` beside the installed app, or in `/usr/share/doc/ggbrowser` on Linux.
