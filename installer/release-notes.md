**GGBrowser now shows what takes space, opens archives, and explains itself.** All of this works on Windows and Linux.

**Early days:** only a few people have used it yet. Try file actions on unimportant files first, and keep backups.

## New

- **What takes space:** F7 draws a map of a folder or a whole drive, by type or by size. The normal list now shows how large folders are, too.
- **Archives:** ZIP, 7z and tar files open like folders, and you can search in them. Take out single files or extract everything. **Compress…** makes ZIP, 7z and tar.zst archives, with a password for ZIP and 7z if you like. RAR isn't supported.
- **Rename many files at once:** select them and press F2. You see every new name first, and one undo brings the old ones back.
- **Search from any program** with Ctrl+Alt+F or keys you choose. It is off until you turn on **Search from anywhere** in Ctrl+K. On Linux, that shows what to add to your desktop's settings.
- **Saved searches:** Ctrl+S keeps a search in the side bar.
- **Paste a path** into the bar at the top to go there.
- **Copy path, Open with, Open a terminal here and Properties** in the right-click menu.
- **A tour and a list of all keys:** click **?** at the top right, or press F1.

## Good to know

- After the update, the search service reads your drives once again, because it now also notes how much space files take. Until that is done, which usually takes less than a minute, searches can miss files.
- Folder sizes in the list need the search service. The map also works without it, only slower.

## Install on Windows

If you have an older version, press Ctrl+K and choose **Check for updates**. Otherwise, download `GGBrowser-Setup.exe` below and run it. It needs 64-bit Windows 10 (1809) or 11 and an administrator, because the search service reads the drives' file tables.

It **isn't signed yet** (see our [code signing policy](https://github.com/MitchTravis0/GGBrowser#code-signing-policy)), so Windows says "unknown publisher" and may show "Windows protected your PC". You can compare the checksum at the end first.

## Install on Linux

For Ubuntu, Debian and systems based on them, download the `.deb` file below. Then run this in the folder where it is:

```sh
sudo apt install ./ggbrowser_0.3.0_amd64.deb
```

For Arch Linux and Omarchy, the [README](https://github.com/MitchTravis0/GGBrowser#linux) shows how to build the package. It also lists the known limits.

