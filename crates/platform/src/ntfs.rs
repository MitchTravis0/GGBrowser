//! Scans a whole NTFS drive by reading its Master File Table (MFT), which describes every file,
//! instead of opening each folder. Needs administrator rights on Windows, or read access to the
//! disk on Linux.
//!
//! Windows does not check permissions here, so the result includes names that the user may not be
//! allowed to see. Whatever shows them has to filter.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use ggb_core::{BuildError, Entry, IndexBuilder};
use ntfs_mft::{FileNameNamespace, NtfsFileReference, NtfsName, RawMftLeanEntry, RawMftLeanScanOptions, Volume};
use rayon::prelude::*;

use crate::record::{restore_sector_ends, used};
use crate::walk::add_root;
use crate::{Report, ScanError, Scanner};

/// The drive's top folder always has this number.
pub(crate) const ROOT: u64 = 5;
/// The same, as a whole reference. Its sequence never changes.
pub(crate) const ROOT_FILE: u64 = 5 << 48 | ROOT;
/// Holds NTFS's own files, which Windows never lists.
const EXTEND: u64 = 11;
/// The numbers below this are NTFS's own files too.
pub(crate) const FIRST_USER_RECORD: u64 = 24;
/// Set in the tags of links and mounted drives, but not of cloud or compressed files.
pub(crate) const NAME_SURROGATE: u32 = 0x2000_0000;
/// Marks a short 8.3 name.
#[cfg(any(windows, test, target_os = "linux"))]
pub(crate) const DOS_NAME: u8 = 2;

pub struct NtfsTable {
    pub threads: usize,
    /// How much each thread reads at a time.
    pub buffer_bytes: usize,
    /// Also find out which permissions each folder has, and how much space everything takes on the drive. This reads the table a second time.
    pub details: bool,
}

impl Default for NtfsTable {
    fn default() -> Self {
        // The disk is the limit, not the processor. More threads save a second or two on an SSD, but
        // make a hard disk jump around and take more than twice as long.
        Self { threads: 1, buffer_bytes: 256 * 1024, details: true }
    }
}

impl Scanner for NtfsTable {
    /// `root` must be the top folder of an NTFS drive.
    fn scan(&self, root: &Path, index: &mut IndexBuilder, cancel: &AtomicBool) -> Result<Report, ScanError> {
        let root = fs::canonicalize(root).map_err(ScanError::Root)?;
        let volume = open(&root).map_err(ScanError::Root)?;
        let start = Instant::now();
        let mut table = read(&volume, self.threads, self.buffer_bytes, cancel)?;
        if self.details {
            table.details = read_details(&volume, cancel)?;
        }
        drop(volume);
        let table_time = start.elapsed();
        let id = add_root(&root, index).map_err(ScanError::Build)?;
        Ok(Report { table_time, ..table.add_to(index, id, cancel)? })
    }
}

#[cfg(not(windows))]
fn open(root: &Path) -> io::Result<Volume> {
    Volume::from_mount_point(root).map_err(to_io)
}

#[cfg(windows)]
fn open(root: &Path) -> io::Result<Volume> {
    Volume::from_drive_letter(drive_letter(root)?).map_err(to_io)
}

/// `root` must be the top of a drive, in the form that `canonicalize` gives.
#[cfg(windows)]
pub(crate) fn drive_letter(root: &Path) -> io::Result<char> {
    use std::path::{Component, Prefix};
    let mut parts = root.components();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Component::Prefix(prefix)), Some(Component::RootDir), None) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Ok(letter.to_ascii_uppercase() as char),
            _ => Err(io::Error::new(io::ErrorKind::Unsupported, "only local drives with a letter are supported")),
        },
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "name a whole drive, such as C:\\")),
    }
}

fn to_io(error: ntfs_mft::MftError) -> io::Error {
    match error {
        ntfs_mft::MftError::Io(error) => error,
        ntfs_mft::MftError::NotElevated => io::Error::new(io::ErrorKind::PermissionDenied, error),
        error => io::Error::other(error),
    }
}

/// One name of one file.
struct Row {
    file: NtfsFileReference,
    parent: NtfsFileReference,
    size: u64,
    modified: i64,
    /// Where the name starts in `Part::names`.
    name_at: u32,
    name_len: u16,
    kind: RowKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKind {
    File,
    Folder,
    Link,
}

/// What one thread read.
#[derive(Default)]
struct Part {
    names: Vec<u8>,
    rows: Vec<Row>,
    nameless: usize,
}

struct Table {
    parts: Vec<Part>,
    details: Details,
}

fn read(volume: &Volume, threads: usize, buffer: usize, cancel: &AtomicBool) -> Result<Table, ScanError> {
    let scanned = |error| ScanError::Root(to_io(error));
    let mft = volume.raw_mft().map_err(scanned)?;
    let options = RawMftLeanScanOptions::builder()
        .start_record(FIRST_USER_RECORD)
        .collect_dos_file_name_links(false)
        .buffer_bytes(NonZeroUsize::new(buffer).unwrap_or(ntfs_mft::DEFAULT_BUFFER_BYTES))
        .build();
    let mut parts = Vec::new();
    mft.parallel()
        .lean()
        .scan_options(options)
        .workers(NonZeroUsize::new(threads).unwrap_or(NonZeroUsize::MIN))
        .try_fold_records_cached_enrich(
            Part::default,
            |part: &mut Part, entry| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ScanError::Cancelled);
                }
                part.add(&entry)
            },
            |part| {
                parts.push(part);
                Ok(())
            },
        )
        .map_err(|error| match error {
            ntfs_mft::ScanError::Scanner(error) => scanned(error),
            ntfs_mft::ScanError::Consumer(error) => error,
        })?;
    Ok(Table { parts, details: Details::default() })
}

/// For each folder's record number, its sequence and the number of its permissions.
type Permissions = HashMap<u64, (u16, u32)>;

#[derive(Default)]
struct Details {
    permissions: Permissions,
    /// How many bytes of the drive the file with each number takes.
    used: Vec<u64>,
}

/// What `ntfs-mft` leaves out: the permission numbers, and how much space files with holes, compressed files and
/// folders take. So this goes through the table again.
fn read_details(volume: &Volume, cancel: &AtomicBool) -> Result<Details, ScanError> {
    let scanned = |error| ScanError::Root(to_io(error));
    let mft = volume.raw_mft().map_err(scanned)?;
    let size = mft.file_record_size();
    let mut table = mft.byte_reader().map_err(scanned)?;
    let mut left = table.len() / size as u64;
    let mut details = Details { permissions: Permissions::new(), used: vec![0; left as usize] };
    let mut buffer = vec![0; size * 1024];
    let mut number = 0;
    while left > 0 {
        if cancel.load(Ordering::Relaxed) {
            return Err(ScanError::Cancelled);
        }
        let records = left.min(1024) as usize;
        let bytes = &mut buffer[..records * size];
        table.read_exact(bytes).map_err(ScanError::Root)?;
        for record in bytes.chunks_exact_mut(size) {
            restore_sector_ends(record);
            if let Some(found) = folder_permissions(record) {
                details.permissions.insert(number, found);
            }
            if let Some((file, used)) = used(record, number)
                && let Some(sum) = details.used.get_mut(file as usize)
            {
                *sum = sum.saturating_add(used);
            }
            number += 1;
        }
        left -= records as u64;
    }
    Ok(details)
}

/// The sequence and permission number in a folder's record. `None` for anything else, and for folders
/// from before Windows 2000, which have no such number.
fn folder_permissions(record: &[u8]) -> Option<(u16, u32)> {
    const IN_USE_FOLDER: u16 = 3;
    const STANDARD_INFORMATION: u32 = 0x10;
    let u16_at = |at: usize| Some(u16::from_le_bytes(record.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(record.get(at..at + 4)?.try_into().ok()?));
    if record.get(..4)? != b"FILE" || u16_at(0x16)? & IN_USE_FOLDER != IN_USE_FOLDER {
        return None;
    }
    // Attributes are sorted by type and this is the lowest, so it always comes first.
    let attribute = usize::from(u16_at(0x14)?);
    if u32_at(attribute)? != STANDARD_INFORMATION || record.get(attribute + 8) != Some(&0) {
        return None;
    }
    let length = u32_at(attribute + 0x10)?;
    let field = attribute + usize::from(u16_at(attribute + 0x14)?) + 0x34;
    // NTFS swaps out the last two bytes of each 512 while on disk. This is always well before them.
    if length < 0x38 || field + 4 > 510 {
        return None;
    }
    Some((u16_at(0x10)?, u32_at(field)?)).filter(|&(_, number)| number != 0)
}

impl Part {
    fn add(&mut self, entry: &RawMftLeanEntry) -> Result<(), ScanError> {
        // Free slots, and overflow records that belong to another file.
        if !entry.is_used || entry.base_reference().is_some() {
            return Ok(());
        }
        let kind = match entry.reparse_tag {
            Some(tag) if tag & NAME_SURROGATE != 0 => RowKind::Link,
            _ if entry.is_directory => RowKind::Folder,
            _ => RowKind::File,
        };
        let mut added = false;
        let mut name = |parent, name: &NtfsName| {
            if !name.is_empty() {
                added = true;
                self.push(entry, kind, parent, name)?;
            }
            Ok(())
        };
        // `links` is only filled in when there is more than one name.
        if entry.links.is_empty() {
            name(entry.parent_reference, &entry.file_name)?;
        }
        // An 8.3 name on its own is still the file's name, but beside a long one it is only an alias.
        let long = entry.links.iter().any(|link| link.namespace != FileNameNamespace::Dos);
        // Only a damaged drive has more than one for a folder.
        let most = if entry.is_directory { 1 } else { usize::MAX };
        for link in entry.links.iter().filter(|link| !long || link.namespace != FileNameNamespace::Dos).take(most) {
            name(link.parent_reference, &link.file_name)?;
        }
        self.nameless += usize::from(!added);
        Ok(())
    }

    fn push(
        &mut self,
        entry: &RawMftLeanEntry,
        kind: RowKind,
        parent: NtfsFileReference,
        name: &NtfsName,
    ) -> Result<(), ScanError> {
        let start = self.names.len();
        let name_at = u32::try_from(start).map_err(|_| ScanError::Build(BuildError::TooLarge))?;
        push_wtf8(name.as_utf16().iter().copied(), &mut self.names);
        self.rows.push(Row {
            file: entry.file_reference,
            parent,
            size: if kind == RowKind::File { entry.real_size } else { 0 },
            modified: unix_seconds(entry.si_modified.raw()),
            name_at,
            // At most 255 units of up to three bytes each.
            name_len: (self.names.len() - start) as u16,
            kind,
        });
        Ok(())
    }
}

impl Table {
    /// Adds everything that can be reached from the top folder.
    fn add_to(self, index: &mut IndexBuilder, root: u32, cancel: &AtomicBool) -> Result<Report, ScanError> {
        let mut report = Report::default();
        let row = |(part, row): (u32, u32)| &self.parts[part as usize].rows[row as usize];
        let name = |(part, row): (u32, u32)| {
            let part = &self.parts[part as usize];
            let row = &part.rows[row as usize];
            &part.names[row.name_at as usize..][..row.name_len as usize]
        };

        // Grouped by folder. Sorting by name as well makes the result the same every time.
        let mut order: Vec<(u32, u32)> = Vec::with_capacity(self.parts.iter().map(|part| part.rows.len()).sum());
        for (number, part) in self.parts.iter().enumerate() {
            order.extend((0..part.rows.len() as u32).map(|row| (number as u32, row)));
        }
        order.par_sort_unstable_by(|&a, &b| {
            (row(a).parent.record_number(), name(a)).cmp(&(row(b).parent.record_number(), name(b)))
        });

        // The numbers of NTFS's own folders are never reused, so any reference to them is right.
        let system = |number| NtfsFileReference::new(number);
        let mut folders = vec![(system(ROOT), Some(root)), (system(EXTEND), None)];
        let mut done = vec![false; order.len()];
        let mut reached = 0;
        // Folders above a drive that is mounted inside another one have no number on this drive.
        report.files_of.extend((0..root).map(|id| u64::MAX - u64::from(id)));
        report.files_of.push(ROOT_FILE);
        while let Some((folder, id)) = folders.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Err(ScanError::Cancelled);
            }
            let number = folder.record_number();
            if let Some(id) = id
                && let Some(&(sequence, permissions)) = self.details.permissions.get(&number)
                && (number < FIRST_USER_RECORD || sequence == folder.sequence())
            {
                report.permissions.push((id, permissions));
            }
            let start = order.partition_point(|&at| row(at).parent.record_number() < number);
            for at in start..order.len() {
                let item = row(order[at]);
                if item.parent.record_number() != number {
                    break;
                }
                // A different sequence means the folder was deleted and its number reused. An item
                // already done means a damaged table whose folders contain each other.
                let same = number < FIRST_USER_RECORD || item.parent == folder;
                if !same || std::mem::replace(&mut done[at], true) {
                    continue;
                }
                reached += 1;
                let mut child = None;
                if let Some(parent) = id {
                    let is_dir = item.kind == RowKind::Folder;
                    let entry = Entry {
                        name: name(order[at]),
                        parent: Some(parent),
                        size: item.size,
                        used: self.details.used.get(item.file.record_number() as usize).copied().unwrap_or(item.size),
                        modified: item.modified,
                        is_dir,
                    };
                    child = Some(index.push(entry).map_err(ScanError::Build)?);
                    report.files_of.push(item.file.get());
                    match item.kind {
                        RowKind::File => report.files += 1,
                        RowKind::Folder => report.folders += 1,
                        RowKind::Link => report.links += 1,
                    }
                }
                if item.kind == RowKind::Folder {
                    folders.push((item.file, child));
                }
            }
        }
        report.unplaced = order.len() - reached + self.parts.iter().map(|part| part.nameless).sum::<usize>();
        Ok(report)
    }
}

/// Windows counts in 100 ns steps from 1601.
pub(crate) fn unix_seconds(windows: u64) -> i64 {
    (windows / 10_000_000) as i64 - 11_644_473_600
}

/// Adds a name as UTF-8, or as WTF-8 when it is not valid UTF-16.
pub(crate) fn push_wtf8(name: impl Iterator<Item = u16>, bytes: &mut Vec<u8>) {
    for unit in char::decode_utf16(name) {
        match unit {
            Ok(c) => bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            Err(error) => {
                let unit = error.unpaired_surrogate();
                bytes.extend([0xE0 | (unit >> 12) as u8, 0x80 | (unit >> 6 & 0x3F) as u8, 0x80 | (unit & 0x3F) as u8]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static GO: AtomicBool = AtomicBool::new(false);

    fn reference(record: u64, sequence: u16) -> NtfsFileReference {
        NtfsFileReference::try_from_parts(record, sequence).unwrap()
    }

    fn table(rows: &[(NtfsFileReference, NtfsFileReference, &str, RowKind)]) -> Table {
        // Two parts, as if two threads had read them.
        let mut parts = vec![Part::default(), Part::default()];
        for (i, &(file, parent, name, kind)) in rows.iter().enumerate() {
            let part = &mut parts[i % 2];
            let name_at = part.names.len() as u32;
            part.names.extend_from_slice(name.as_bytes());
            part.rows.push(Row { file, parent, size: 7, modified: 9, name_at, name_len: name.len() as u16, kind });
        }
        Table {
            parts,
            details: Details {
                permissions: Permissions::from([(ROOT, (5, 500)), (90, (3, 700)), (40, (1, 800))]),
                used: vec![1; 41],
            },
        }
    }

    fn paths(table: Table) -> (Vec<String>, Report) {
        let mut builder = IndexBuilder::default();
        let root =
            builder.push(Entry { name: b"C:", parent: None, size: 0, used: 0, modified: 0, is_dir: true }).unwrap();
        let report = table.add_to(&mut builder, root, &GO).unwrap();
        let (index, detached) = builder.finish().unwrap();
        assert_eq!(detached, 0);
        let mut paths: Vec<_> =
            (1..index.len() as u32).map(|id| String::from_utf8(index.path(id, b'/')).unwrap()).collect();
        paths.sort();
        (paths, report)
    }

    #[test]
    fn builds_the_tree() {
        use RowKind::*;
        let root = reference(ROOT, 5);
        let (found, report) = paths(table(&[
            // Children can come before their folder.
            (reference(50, 1), reference(90, 3), "a.txt", File),
            (reference(90, 3), root, "docs", Folder),
            // One file with two names in different folders.
            (reference(51, 1), root, "one", File),
            (reference(51, 1), reference(90, 3), "two", File),
            (reference(52, 1), root, "junction", Link),
        ]));
        assert_eq!(found, ["C:/docs", "C:/docs/a.txt", "C:/docs/two", "C:/junction", "C:/one"]);
        assert_eq!((report.files, report.folders, report.links, report.unplaced), (3, 1, 1, 0));
        let root_file = root.get();
        assert_eq!(report.files_of.len(), 6);
        assert_eq!((report.files_of[0], root_file), (ROOT_FILE, ROOT_FILE));
        assert_eq!(report.files_of.iter().filter(|&&file| file == reference(51, 1).get()).count(), 2);
        // The drive itself, then "docs".
        assert_eq!(report.permissions, [(0, 500), (1, 700)]);
    }

    #[test]
    fn leaves_out_what_has_no_place() {
        use RowKind::*;
        let root = reference(ROOT, 5);
        let (found, report) = paths(table(&[
            (reference(30, 1), reference(EXTEND, 11), "$Deleted", Folder),
            (reference(31, 1), reference(30, 1), "hidden by NTFS", File),
            (reference(40, 2), root, "new folder", Folder),
            // Was in the folder that had number 40 before.
            (reference(41, 1), reference(40, 1), "stale", File),
            (reference(42, 1), reference(999, 1), "folder is gone", File),
            // Damaged: these contain each other.
            (reference(60, 1), reference(61, 1), "x", Folder),
            (reference(61, 1), reference(60, 1), "y", Folder),
        ]));
        assert_eq!(found, ["C:/new folder"]);
        assert_eq!(report.unplaced, 4);
        // The number read for folder 40 was from before it was reused, so it must not count.
        assert_eq!(report.permissions, [(0, 500)]);
    }

    #[test]
    fn survives_a_folder_with_two_places() {
        let folder = reference(70, 1);
        let rows =
            [(folder, reference(ROOT, 5), "a", RowKind::Folder), (folder, folder, "inside itself", RowKind::Folder)];
        assert_eq!(paths(table(&rows)).0, ["C:/a", "C:/a/inside itself"]);
    }

    #[test]
    fn finds_the_permission_number() {
        let mut record = vec![0; 1024];
        record[..4].copy_from_slice(b"FILE");
        record[0x10] = 9;
        record[0x14] = 0x38;
        record[0x16] = 3;
        record[0x38] = 0x10;
        record[0x38 + 0x10] = 0x48;
        record[0x38 + 0x14] = 0x18;
        record[0x38 + 0x18 + 0x34..][..4].copy_from_slice(&0x1234u32.to_le_bytes());
        assert_eq!(folder_permissions(&record), Some((9, 0x1234)));
        // A file, a deleted folder, another attribute first, the old short form, and no number.
        for (at, value) in [(0x16, 1), (0x16, 2), (0x38, 0x30), (0x48, 0x30), (0x14, 0xF0)] {
            let mut changed = record.clone();
            changed[at] = value;
            assert_eq!(folder_permissions(&changed), None, "{at:#x}");
        }
        // Damaged records must not panic, whatever they hold.
        for at in 0..record.len() {
            folder_permissions(&record[..at]);
            let mut changed = record.clone();
            changed[at] = 0xFF;
            folder_permissions(&changed);
        }
    }

    /// Our own reader of single records must say the same as `ntfs-mft` about every file.
    #[cfg(target_os = "linux")]
    fn records_match(volume: &Volume, used: &[u64]) {
        use crate::record::{Found, look_up, restore_sector_ends};
        let mft = volume.raw_mft().unwrap();
        let size = mft.file_record_size();
        let mut table = Vec::new();
        mft.byte_reader().unwrap().read_to_end(&mut table).unwrap();
        let parts = read(volume, 1, 1 << 18, &GO).unwrap().parts;
        let mut files = HashMap::<u64, Vec<(u64, Vec<u8>, u64, i64, bool)>>::new();
        for part in &parts {
            for row in &part.rows {
                let name = part.names[row.name_at as usize..][..row.name_len as usize].to_vec();
                let folder = row.kind == RowKind::Folder;
                files.entry(row.file.get()).or_default().push((row.parent.get(), name, row.size, row.modified, folder));
            }
        }
        let mut unclear = 0;
        for (&file, expected) in &mut files {
            let found = look_up(file, &mut |number| {
                let start = number as usize * size;
                let mut record = table[start..start + size].to_vec();
                restore_sector_ends(&mut record);
                Ok(Some(record))
            });
            let Found::File(found) = found.unwrap() else {
                unclear += 1;
                continue;
            };
            let mut names: Vec<_> = found
                .names
                .into_iter()
                .map(|(folder, name)| {
                    let mut bytes = Vec::new();
                    push_wtf8(name.into_iter(), &mut bytes);
                    (folder, bytes, found.size, found.modified, found.is_dir)
                })
                .collect();
            assert_eq!(found.used, used[file as usize & 0xFFFF_FFFF_FFFF], "{file:x} on the drive");
            names.sort();
            expected.sort();
            assert_eq!(&names, expected, "{file:x}");
        }
        println!("single records: {} files match, {unclear} unclear", files.len() - unclear);
    }

    /// Needs a drive image: `GGB_NTFS_IMAGE=file cargo test -- --ignored image --nocapture`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn reads_an_image() {
        let volume = Volume::from_device_path(std::env::var_os("GGB_NTFS_IMAGE").unwrap()).unwrap();
        let mut results = [1, 16].map(|threads| {
            let (found, report) = paths(read(&volume, threads, 1 << 18, &GO).unwrap());
            println!("{threads} threads: {report:?}");
            found
        });
        assert_eq!(results[0], results[1]);
        let Details { permissions, used } = read_details(&volume, &GO).unwrap();
        let numbers: std::collections::BTreeSet<_> = permissions.values().map(|found| found.1).collect();
        println!("{} folders with permission numbers {numbers:?}", permissions.len());
        println!("{}", std::mem::take(&mut results[0]).join("\n"));
        records_match(&volume, &used);
        assert!(matches!(read(&volume, 4, 1 << 18, &AtomicBool::new(true)), Err(ScanError::Cancelled)));
    }
}
