**GGBrowser now searches instantly on Linux too.** On Windows, this is mostly the same as 0.1.

**Early days:** only a few people have used it yet. Try file actions on unimportant files first, and keep backups.

## New

- **Fast search on Linux**, on ext4 and Btrfs drives, including encrypted ones. New and changed files show up within about a second. Btrfs snapshots are left out.
- **A package for Ubuntu 22.04, Mint 21, Pop!_OS 22.04, Debian 12 or newer.** It passes tests on Ubuntu and Debian, but hardly anyone has tried it on their own PC. Please [tell us](https://github.com/MitchTravis0/GGBrowser/issues) how it goes.
- **A package for Arch Linux and Omarchy** that you build yourself.
- **On Linux, it can tell you about new versions** and shows the command to install them. It asks once whether it may look.

## Install on Windows

If you have 0.1, press Ctrl+K and choose **Check for updates**. Otherwise, download `GGBrowser-Setup.exe` below and run it. It needs 64-bit Windows 10 (1809) or 11 and an administrator, because the search service reads the drives' file tables.

It **isn't signed yet** (see our [code signing policy](https://github.com/MitchTravis0/GGBrowser#code-signing-policy)), so Windows says "unknown publisher" and may show "Windows protected your PC". You can compare the checksum at the end first.

## Install on Linux

For Ubuntu, Debian and systems based on them, download the `.deb` file below. Then run this in the folder where it is:

```sh
sudo apt install ./ggbrowser_0.2.0_amd64.deb
```

For Arch Linux and Omarchy, the [README](https://github.com/MitchTravis0/GGBrowser#linux) shows how to build the package. It also lists the known limits.

