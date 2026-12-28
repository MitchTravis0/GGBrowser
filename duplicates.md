# Rules for finding duplicate files

**Status: agreed by the user on 2026-12-27,** with all five suggestions below. Change them only with the user's consent. Everything in [`file-actions.md`](file-actions.md) also applies here.

## Decisions

| # | Question | Decided | Not chosen |
|---|---|---|---|
| 1 | Where does it look? | In the open folder and everything below it. From Home, on all built-in drives | Always everywhere |
| 2 | Is anything ticked for you at the start? | No. A button **Tick all but one** does it, and you see the result before anything happens | Tick all but one right away: faster, but easier to delete something by accident |
| 3 | Which files are too small to matter? | Under 1 MB. You can change that | Show all. Small files are most of the work and free little space |
| 4 | What about folders of the system and of programs? | Left out. A switch shows them, but they can't be ticked | Treat them like all others. Programs often need their own copy, so deleting one can break them |
| 5 | Are files read again just before deleting? | For the Recycle Bin, only a quick check that nothing changed. Before deleting for good, both are read again in full | Always read again: a little safer, but deleting takes about as long as searching did |

## Six promises

1. **One copy always stays.** Of each group, at least one file can't be ticked. This also holds for Delete, Shift+Delete and "select all" in this view.
2. **Same means the same content,** every byte of it. A name, size or date is never enough. Names and dates can differ.
3. **The copy that stays is checked right before the others go.** If it is gone, changed or can't be read, nothing of that group is deleted.
4. **Nothing is deleted by itself.** Searching only reads. Deleting is always a second step that you start.
5. **Two names of one file aren't duplicates.** Deleting one frees nothing, so hard links count as one file.
6. **What wasn't compared is told:** files that are in use, that you may not open, or that changed meanwhile.

## How it finds them

1. **Same size.** The search service already knows all sizes, so files with a size of their own are never read. Without the service, the app goes through the folders itself.
2. **A small sample.** Of files with the same size, it reads the beginning, middle and end. Most different files drop out here.
3. **The whole content.** What is left is read in full and gets a fingerprint (SHA-256). No two different files with the same one are known. Only files with the same fingerprint are shown as duplicates.

- **It can take a while,** because step 3 reads whole files. The window shows progress, how much is left to read, and the groups found so far. You can stop at any time and keep what was found. Files are deleted only from groups that are finished.
- **It goes easy on the PC:** a hard disk reads one file at a time, and browsing and searching go on meanwhile.
- **Nothing is kept or sent.** The fingerprints are gone when you close the view.
- **Only files you may open** are compared and shown. The service never reads the content of files. The app does, with your rights.

### Never compared
- Empty files, links, and folders as a whole
- Cloud files that aren't on this PC, because reading would download them
- What is inside archives
- Whatever is in the Recycle Bin, and Btrfs snapshots
- Network drives, in this version

## What you see

- **One group per content,** largest gain first: "3 copies, 4.2 GB each, 8.4 GB can be freed".
- For each file: name, folder, date, and which one stays. Preview, Open and "Show in its folder" work as usual.
- **"Tick all but one"** asks which one to keep: the oldest, the newest, or the one in a folder that you choose. If several fit, or none does, it ticks nothing in that group and says so.
- **Copies in folders of the system and of programs** never count as the one that stays, because removing the program would delete them.
- **Different drives** are pointed out, because a second copy on another drive may be your backup. If the copy that would stay is on a removable drive, the window warns about it.
- The line at the bottom always says how many files are ticked, and how much space they take.

## Deleting

- **Delete** puts the ticked files in the Recycle Bin (trash on Linux). The whole step is one undo.
- **The space is only free once the bin is emptied.** The result says so. The app never empties it by itself.
- **Shift+Delete** deletes for good after its usual question, which also says how many groups it is about. **Cancel** is the default.
- **Files that can't go to the bin** are asked about separately, as always.

For each file, in this order:

1. The copy that stays is opened. On Windows, it is held so that no program can change or delete it until the group is done. Linux can't do that, so it is checked again afterwards.
2. Both must still be the same files as when they were compared (identity, size and date). Otherwise the file is skipped and named.
3. Both must still be two different files. Two ways to the same file, such as a folder that is mounted twice, are never treated as two copies.
4. Only then does the one file go.

If the copy that stays turns out to be gone or changed afterwards, the file is brought back from the bin at once. After deleting for good that isn't possible, which is why both are read again before.

## Special cases

| What happens | Result |
|---|---|
| **You stop while deleting** | What is in the bin stays there and can be undone. The rest is untouched |
| **Crash or power cut** | Each file is in its place, in the bin, or gone for good if you chose that. One copy of each group is always in its place |
| **A file changes after it was found** | It leaves its group. It can only come back by searching again |
| **You rename or move a file in this view** | The group follows it, if the app did it. Otherwise it counts as changed |
| **The drive can't say which file is which** (some USB drives) | Shown, but can't be ticked, because promise 5 can't be kept |
| **A file has hard links elsewhere** | Shown with a note that deleting one name frees nothing |
| **Btrfs shares the space of copies** | The space that can be freed is an upper limit there, and the window says "up to" |
| **Two windows show the same group** | Only one of them can delete duplicates at a time. Otherwise each could delete the copy that the other one keeps |
| **A drive disappears** | Its files leave their groups. A group with one file left goes |
| **Extra information differs,** such as permissions or the "downloaded" mark | Still duplicates, because the content is the same. The file that stays keeps its own |

## To prove before relying on it

1. How much has to be read on real drives, and how long it takes. Only totals get noted, no names.
2. That holding the copy that stays really stops other programs on NTFS from changing, renaming or deleting it, also through its folder.
3. That reading doesn't download cloud files, and doesn't change dates that people see.
4. How the service gives all files of the same size without needing much memory, and that it only gives those the user may see.

## How it will be tested

- Only on files the tests create, in temporary folders.
- Random sets of files with copies, near copies (one byte differs at the start, middle or end), hard links and links, compared with a simple slow check.
- Another program changes, replaces and removes the copy that stays, at the worst moments.
- The app is killed at every step. After each, promise 1 must hold.
- Mistakes are planted in each promise, and a test has to notice.

## Not in this version

Similar pictures or music, whole folders that are the same, replacing copies with links, network drives, and searching for duplicates by itself on a schedule.
