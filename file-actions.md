# Rules for copy, move, rename and delete

**Status: agreed by the user on 2026-12-25,** with all four suggestions below. Change them only with the user's consent.

## Decisions

| # | Question | Decided | Not chosen |
|---|---|---|---|
| 1 | Should Delete ask first when the file goes to the trash? | No. It can be undone, and the window says what it did | Always ask |
| 2 | After a move to another drive, what happens to the originals? | Deleted once every copy is complete and checked, which frees the space | Put in the trash, which is safer but frees nothing |
| 3 | How long can an action be undone? | Until the window is closed | Also after a restart, which means keeping a list of file names on disk |
| 4 | Can files be deleted permanently in version one? | Yes, with Shift+Delete and a question each time | Trash only |

## Five promises

1. **A complete copy always exists.** No step removes the only complete copy of a file, except a permanent delete, or a replace without a trash, that you confirmed.
2. **Nothing is overwritten without asking.** This also holds if a file appears after the check: the last step is one that fails if the name is taken.
3. **Half a file never looks finished.** Copies are written under a temporary name in the target folder and get their real name when complete.
4. **Only the file you saw is touched.** Its identity is remembered when you choose it. If another file has that name by then, the action skips it and says so. Search results can be a little old, so this matters.
5. **Every result is reported.** What was done, skipped or failed, and why. A partly failed action never looks like a success.

## What each action does

| Action | How | Undo | Can't be undone when |
|---|---|---|---|
| **Rename** | One step, all or nothing | Renames it back | The old name is taken again |
| **Move, same drive** | One step per item, all or nothing | Moves it back | The old place is taken or gone |
| **Move, other drive** | Copies everything, checks it, then removes the originals | Moves it back the same way | As above, or the drive is missing or full |
| **Copy** | Temporary name, then the real name | Puts the copies in the trash | There is no trash on that drive. Then undo asks before deleting them |
| **Replace** | The old file goes to the trash just before the new one takes its name | Puts the new one in the trash and brings the old one back | There is no trash on that drive. The question says so beforehand |
| **Trash** | The system's own trash | Brings it back to its old place | The trash was emptied, or the old place is taken |
| **Permanent delete** | Only after its own question | **Never** | Always |

### Undo
- **Last action first.** Each action, however many files, is one undo.
- **Undo never overwrites and never deletes changed files.** A file that changed since the action is left alone and named in the report. The rest is undone.
- **Folders** that the action created are removed only if they are empty.
- **Ctrl+Z** undoes a file action only when the search box is empty. Otherwise it undoes typing. A visible **Undo** button after each action works either way.
- There is no redo in version one.

## When a name is taken

All conflicts found at the start are asked in one go, before anything changes. Any that appear later are asked at the end.

| Conflict | Choices |
|---|---|
| File and file | **Keep both** (default), Skip, Replace. Shows size and date of each |
| Folder and folder | **Merge** (default), Keep both, Skip. A folder is never replaced as a whole. Files inside that clash are asked as above |
| File and folder | **Keep both** (default), Skip. Never replace |

- "Do the same for the rest" is off at first, and covers only the same kind of conflict.
- **Keep both** adds a number: `report (2).txt`.
- Closing the question or pressing Escape means the whole action doesn't start.
- Renaming to a taken name is refused. It offers no replace. Changing only capitals is allowed.

## Deleting
- **Delete** uses the trash. **Shift+Delete** deletes permanently.
- The permanent question names the file, or gives the number of files and folders, and says it can't be undone. **Cancel** is the default, and there is no "don't ask again".
- **If something can't go to the trash,** for example on some USB or network drives or because it is too big, nothing is deleted. It asks the permanent question for exactly those items. The system must never turn a trash into a permanent delete silently.
- Deleting a link removes the link, never what it points to.

## When it is interrupted

| What happens | Result |
|---|---|
| **Cancel a copy** | The unfinished file is removed. Finished copies stay, and can be undone |
| **Cancel a move to another drive** | While copying: every original is still there, and the copies made so far are removed. Once originals are being removed, it stops: each file is complete in one place or both, and the report says which |
| **One file fails** (in use, no permission) | The others go on. The original of a failed file stays |
| **The target drive fills up or disappears** | Stops. Originals stay. Free space is checked beforehand too |
| **An original changes during a move** | That original is kept and reported |
| **Closing the window** | Asks whether to wait or cancel |
| **Crash or power cut** | See below |

**After a crash,** nothing continues by itself. Before each step, the app writes down what it is about to do, in a file that only the user, administrators and the system can read. It holds file names, so it is deleted when the action ends. At the next start the window says what was finished, and offers to remove unfinished temporary files. It only removes files that are in that list and still have the same identity.

Replacing is the most delicate action. This is what a crash can leave:

| Crash | Old file | New file | At the next start |
|---|---|---|---|
| While copying | In place | Unfinished, temporary name | Offers to remove the unfinished file |
| Copy complete | In place | Complete, temporary name | Offers to finish or remove it |
| Old one in the trash, new one not named yet | In the trash | Complete, temporary name | Offers to finish, or to bring the old one back |
| Done | In the trash | In place | Nothing to do |

On a drive without a trash, the old file stays under a temporary name until the new one has its name, and only then is deleted. A crash in between offers the same choices.

"Complete" means that the system reported the data as written to disk and the size matches. Files aren't read again to compare them, because that would take about twice as long.

## Special cases
- **Refused outright:** copying or moving a folder into itself, a file onto itself (also through a link), deleting or moving a whole drive, and names that the system doesn't allow or would change.
- **Links** are copied as links and never followed. If the system doesn't allow creating one, it is skipped and reported.
- **Permissions:** as far as the documentation says (test 4 below), copies, and files moved to another drive, get the permissions of the new folder, so other people may be able to see them there.
- **Downloaded files** keep their mark, so Windows still warns. If the target drive can't store the mark, the report says so.
- **No administrator rights.** The app never asks for them in this version. It reports what it wasn't allowed to do.
- **Cloud files** that aren't on this PC yet (such as OneDrive) are skipped and reported until this is tested.

## To prove before relying on it

The documentation doesn't settle these, so each gets a test first:

1. How to tell on Windows that an item can't be recycled **before** it is deleted. Done: Windows' own answer is wrong for a single file larger than the bin. So each file keeps a second name (hard link) until it has arrived. Drives that can't do that count as having no trash, so the window asks about deleting for good.
2. How to find an item in the Recycle Bin again for undo, also if two have the same name. Done: Windows says where it put it, and its identity stays the same. Its permissions don't, so undo sets them again.
3. That renaming without the replace option fails if the name is taken, on NTFS, exFAT and network drives. NTFS is done: true, except between two names of the same file (hard links), which we refuse ourselves.
4. Which permissions a file has after a move on the same drive and after a copy. Done: after a copy, or a move to another drive, those of the new folder. After a move on the same drive it keeps its own.
5. On Linux, what to do on drives that don't support renaming without replacing. Until then the action is refused there.

## How it will be tested
- Only on files the tests create, in temporary folders on G:. Trash tests use the real Recycle Bin, and remove only their own files from it.
- Thousands of random actions and undos, compared with a simple model of what should be there.
- The program is killed at every step of every action. After each, promise 1 must hold.
- Another program creates, changes and removes files at the worst moments.
- Full drive, file in use, no permission, no trash.

## Order of building
1. Selecting several files (done)
2. Rename and its undo (done; one file at a time)
3. Trash and its undo (done; on drives without hard links it asks about permanent delete)
4. Copy, with the questions about conflicts (done)
5. Move, then replace (done)
6. Permanent delete (done)
7. Replace on drives without a trash (done; not yet tried on a real USB stick)
8. Undo of copies on drives without a trash (done; not yet tried on a real USB stick)

Creating a new folder isn't in the brief. It would fit with step 2 if you want it.

## What the systems say

- [MoveFileEx](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw): folders can't move to another drive in one step. A file moved to another drive gets the new folder's default permissions, and the move counts as successful even if the original couldn't be deleted. So we copy and remove in separate steps.
- [CopyFileEx](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-copyfileexw): can refuse a taken name, removes the partial file when cancelled, and keeps extra streams, which hold the "downloaded" mark.
- [ReplaceFile](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-replacefilew): one of its failures leaves the old file gone and the new one unnamed if no backup was asked for. So we don't use it that way.
- [IFileOperation](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-ifileoperation-setoperationflags): has a flag to recycle and a flag to warn if something would be destroyed instead. It doesn't say what happens to items that can't be recycled.
- [rename on Linux](https://man7.org/linux/man-pages/man2/rename.2.html): can refuse a taken name, but not on every file system, and never works across drives.
- [Trash on Linux](https://specifications.freedesktop.org/trash/1.0/): the note about where a file came from is written before the file is moved. If the drive has no usable trash, a program may use the one in the home folder or refuse. We refuse, and ask.
