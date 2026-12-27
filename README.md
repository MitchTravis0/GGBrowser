<div align="center">

<img src="assets/logo.svg" width="88" alt="">

# GGBrowser

**The file browser where search is instant.**

Start typing and your files are there, from every built-in drive.<br>
For Windows and Linux. Free and open source.

[**Download for Windows**](https://github.com/MitchTravis0/GGBrowser/releases/latest) · [Install on Linux](#linux) · [How fast is it?](#how-fast-is-it)

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/search-light.png">
  <img src="docs/search-dark.png" alt="Searching for “summer” finds folders, pictures, music and documents, with a preview of the selected picture">
</picture>

</div>

| **7 ms** | **0.2 s** | **1.4 s** | **0** |
|:---:|:---:|:---:|:---:|
| from a key press to results, among 4 million files | from opening the app to the first results | to list 1.15 million files on a Linux PC | accounts, ads or telemetry |

<sub>Typical times on our own PCs. [All numbers and how we measured them](#how-fast-is-it).</sub>

> **Early days:** this is version 0.3, and only a few people have used it yet. Try file actions on unimportant files first, and keep backups.

## What it does

**Finds files as you type.** By name, on all your built-in drives at once: NTFS on Windows, ext4 and Btrfs on Linux. Narrow it down with a click, or type filters such as `ext:pdf,docx`, `size:>10m`, `date:2024` or `under:"C:\My Files"`. Save searches you need often in the side bar. A shortcut can open the search from any program.

**Shows you what's inside.** A preview beside the list, and a grid for folders full of pictures.

![A folder of landscape pictures as a grid, with a preview of the selected one](docs/grid.png)

**Shows you what takes space.** The list tells how large folders are, and F7 draws a map of a folder or a whole drive, coloured by type or by size.

![A map of a home folder: large blocks for videos and music, small ones for documents](docs/space.png)

**Makes tidying up easy.** Two folders side by side, tabs, pinned folders, and dragging, also to and from Explorer. Copy, move, rename and delete, with undo where that is possible. Rename many files at once, and see every new name before anything happens.

![Two folders side by side](docs/split.png)

**Handles archives.** ZIP, 7z and tar files open like folders. Take out only what you need, extract everything, or make your own ZIP, 7z and tar.zst, with a password for ZIP and 7z if you like. On our PC, it made ZIPs [twice as fast as Windows' own `tar`, and 7z files nearly four times as fast](#how-fast-is-it). Damaged files in a ZIP or 7z are named, a half-finished archive never gets its real name, and a harmful one can't put files outside the folder you chose.

**Works without the mouse.** Ctrl+K lists every action with its key, so there is nothing to memorise. New here? The **?** button opens a short tour and a list of all keys.

![The list of all actions, with their keys](docs/actions.png)

**Stays on your PC.** It only goes online to look for updates, and only if you allow that. Everyone on a shared PC only finds files in folders that they are allowed to open.

It comes in dark and light. The pictures show the real app with made-up files.

## How fast is it?

**On a Windows PC with 4.2 million files** on an NVMe SSD, a SATA SSD and a hard disk:

| | |
|---|---|
| From a key press to results | 7 ms typically, 56 ms at worst |
| From opening the app to the first results | 0.19 to 0.25 s |
| Scrolling through 10,000 results | 144 frames a second, none late |
| Listing all three drives for the first time | 23 to 27 s |
| Starting again later | 3 s |
| Memory | about 105 MB per million files, and 190 MB for the window |

**On Linux:**

| | |
|---|---|
| Listing 1.15 million files for the first time, on a PC with Omarchy | 1.4 s |
| A new file shows up in search | after about 0.5 s |
| Memory of the search service | about 130 MB for a million files |

**Making archives on Windows,** from 12,072 source code files (about 190 MB):

| | GGBrowser | Windows' own `tar` | Size, ours and `tar` |
|---|---|---|---|
| ZIP | 1.6 s | 3.6 s | 37 and 37 MB |
| 7z | 6.3 s | 23.9 s | 15 and 14 MB |
| tar.zst | 1.3 s | 1.2 s | 23 and 23 MB |

It uses all processor cores for this, and waits until the archive is safely on the drive. Extracting is not faster: 645 files took 0.8 to 1.0 s, and 0.6 to 1.0 s with `tar`, which doesn't wait for the drive (one run each).

<details>
<summary><b>The search engine alone, by kind of search</b></summary>

One million made-up names, 1,000 searches of each kind (500 for typing). 95 of 100 searches were at least this fast:

| Search | Time |
|---|---|
| Rare word | 0.5 ms |
| Common word | 2.0 ms |
| Several words | 1.8 ms |
| `ext:` | 2.4 ms |
| `size:` | 2.8 ms |
| `date:` | 2.8 ms |
| Typing a word | 3.1 ms |
| One letter, a third of all names match | 5.1 ms |

To repeat it on your PC:

```sh
cargo run --release -p ggb-bench -- generate --out million.ggb
cargo run --release -p ggb-bench -- bench --index million.ggb
```

</details>

<sub>Measured in December 2026 on a Ryzen 7 7800X3D with a 144 Hz screen. That is a fast PC, so expect more on older ones. The Omarchy row is from another PC, and the two below it are from Ubuntu inside Windows. The times for archives are the middle of five runs. Some of the drives had been read before, so the very first listing can take longer.</sub>

## Install

Download `GGBrowser-Setup.exe` from [Releases](https://github.com/MitchTravis0/GGBrowser/releases). It needs 64-bit Windows 10 (1809) or 11 and an administrator, because the search service reads the drives' file tables.

The files **aren't signed yet** (see the [code signing policy](#code-signing-policy)), so Windows says "unknown publisher" and may show "Windows protected your PC". Each release lists a SHA-256 checksum to compare:

```powershell
Get-FileHash GGBrowser-Setup.exe
```

To remove it, use Windows' list of installed apps. That also removes the search service and its lists of files. Your settings stay in `%LOCALAPPDATA%\GGBrowser`.

### Linux

On 64-bit PCs with Ubuntu 22.04, Mint 21, Pop!_OS 22.04, Debian 12 or newer, download the `.deb` file from [Releases](https://github.com/MitchTravis0/GGBrowser/releases) (from version 0.2 on). Then run this in the folder where it is:

```sh
sudo apt install ./ggbrowser_*_amd64.deb
```

This also starts the search service. `sudo systemctl disable --now ggbrowser` turns it off, also for later versions. `sudo apt remove ggbrowser` removes everything except your settings.

On Arch Linux and systems based on it, such as Omarchy (tried on a real one), build the newest state as a package. This needs `git` and `base-devel`, and takes a few minutes:

```sh
git clone https://github.com/MitchTravis0/GGBrowser
cd GGBrowser/installer/linux/arch
makepkg -si
```

To update it later, run `git restore PKGBUILD && git pull && makepkg -si` there. `sudo pacman -R ggbrowser-git` removes it.

## Updates

The first start asks once whether to turn on automatic updates. Then GGBrowser asks GitHub once a day for the newest version, and tells you if there is one. Installing it takes one click and the permission that Windows asks for. If you say no, it never goes online by itself, and **Check for updates** in Ctrl+K looks when you want. You can change your mind there too.

On Linux, it asks the same question, but only tells you about a new version and shows the command that installs it.

It sends nothing about you or your files, but as with any website, GitHub sees your internet address. On Windows, the app only installs what is signed with the project's own key, and only newer versions. The search service never goes online.

## How search works

A small service lists the names, sizes and dates of the files on your drives and follows changes. It never reads what is in your files. The lists are kept in a folder that only the system and administrators can open, and each person on the PC only finds names in folders that they are allowed to look into.

You can leave the service out. Then GGBrowser still browses, and searches inside the open folder, only slower.

## Limits

- Fast search covers built-in NTFS drives. Others, such as most USB sticks, are searched folder by folder.
- On Linux, fast search covers built-in ext4 and Btrfs drives. What is in Btrfs snapshots is left out. It was only tried on a few systems, one of them a real desktop.
- No RAR archives. What is in an archive can't be changed, only taken out.
- The shortcut that works in any program is set up by the app on Windows. On Linux, it shows you what to add to your desktop's settings.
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

## Code signing policy

The files aren't signed yet. We have applied to the SignPath Foundation, and this is how it will work if they accept the project:

Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org).

- **Committer, reviewer and approver:** [MitchTravis0](https://github.com/MitchTravis0). Changes from anyone else are reviewed before they go in, and every release is approved by hand.
- **Only our own programs are signed**, and only as GitHub Actions built them from the source code here.

### Privacy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. The only thing it goes online for is [updates](#updates), from GitHub, if you turned on automatic checks or choose **Check for updates**. [GitHub's privacy statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement) applies to that.

## License

[Apache License 2.0](LICENSE). The setup file also contains other people's work; their licences are in `THIRD-PARTY.txt` beside the installed app, or in `/usr/share/doc/ggbrowser` on Linux.
