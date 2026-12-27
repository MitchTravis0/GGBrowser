//! Reads one file's record from the NTFS file table: its names, size, date and permissions.
//!
//! `ntfs-mft` reads the whole table well, but can't take a single record from Windows, which is
//! the only way to see a file as it is now rather than as it was last written to the disk.

use std::io;

use crate::ntfs::{DOS_NAME, FIRST_USER_RECORD, NAME_SURROGATE, unix_seconds};

/// Record number, without the sequence that says how often it was reused.
pub(crate) fn number(reference: u64) -> u64 {
    reference & 0xFFFF_FFFF_FFFF
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Found {
    /// Deleted, or never there.
    Gone,
    File(Details),
    /// Its record is spread out in a way that isn't supported, or kept changing while it was read.
    Unclear,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Details {
    /// Folder and name, one for each hard link.
    pub names: Vec<(u64, Vec<u16>)>,
    pub size: u64,
    /// Bytes on the drive, with everything that belongs to the file or folder.
    pub used: u64,
    pub modified: i64,
    /// A folder that can be entered, so not a link to one.
    pub is_dir: bool,
    /// The number of its permissions, or 0 if it has none.
    pub permissions: u32,
}

/// Finds out about a file. `get` returns the record in use at a number.
pub(crate) fn look_up(reference: u64, get: &mut dyn FnMut(u64) -> io::Result<Option<Vec<u8>>>) -> io::Result<Found> {
    // Large files have several records, and can change between reading one and the next.
    for _ in 0..3 {
        let Some(bytes) = get(number(reference))? else { return Ok(Found::Gone) };
        let Some(base) = Record::parse(&bytes) else { return Ok(Found::Unclear) };
        // System folders never have their number reused, and some references leave out the sequence.
        let same = base.sequence == (reference >> 48) as u16 || number(reference) < FIRST_USER_RECORD;
        if !base.in_use || !same || base.base != 0 {
            return Ok(Found::Gone);
        }
        if base.unclear {
            return Ok(Found::Unclear);
        }
        let mut whole = base;
        let mut complete = true;
        for other in std::mem::take(&mut whole.others) {
            if number(other) == number(reference) {
                continue;
            }
            let bytes = get(number(other))?;
            let part = bytes.as_deref().and_then(Record::parse);
            let part = part.filter(|part| part.in_use && number(part.base) == number(reference));
            let Some(part) = part else {
                complete = false;
                break;
            };
            whole.names.extend(part.names);
            whole.size = whole.size.or(part.size);
            whole.used = whole.used.saturating_add(part.used);
            whole.tag = whole.tag.or(part.tag);
        }
        if complete {
            return Ok(Found::File(whole.finish()));
        }
    }
    Ok(Found::Unclear)
}

/// What one record says. Files with many names or pieces have several.
#[derive(Default)]
struct Record {
    sequence: u16,
    in_use: bool,
    folder: bool,
    /// The main record of the file, if this isn't it.
    base: u64,
    names: Vec<(u64, u8, Vec<u16>)>,
    size: Option<u64>,
    used: u64,
    modified: u64,
    permissions: u32,
    /// Says what kind of link this is, if any.
    tag: Option<u32>,
    others: Vec<u64>,
    unclear: bool,
}

impl Record {
    fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.get(..4)? != b"FILE" {
            return None;
        }
        let flags = u16_at(bytes, 0x16)?;
        let mut record = Self {
            sequence: u16_at(bytes, 0x10)?,
            in_use: flags & 1 != 0,
            folder: flags & 2 != 0,
            base: u64_at(bytes, 0x20)?,
            ..Self::default()
        };
        let mut at = usize::from(u16_at(bytes, 0x14)?);
        while let Some(kind) = u32_at(bytes, at)
            && kind != u32::MAX
        {
            let length = u32_at(bytes, at + 4)? as usize;
            let attribute = bytes.get(at..at.checked_add(length)?)?;
            if length < 0x18 {
                return None;
            }
            record.add(kind, attribute)?;
            at += length;
        }
        Some(record)
    }

    fn add(&mut self, kind: u32, attribute: &[u8]) -> Option<()> {
        // Attributes too large for the record are elsewhere on the disk.
        let elsewhere = attribute[8] != 0;
        let unnamed = attribute[9] == 0;
        let content = if elsewhere {
            &[]
        } else {
            let start = usize::from(u16_at(attribute, 0x14)?);
            attribute.get(start..start.checked_add(u32_at(attribute, 0x10)? as usize)?)?
        };
        self.used = self.used.saturating_add(on_drive(kind, attribute).unwrap_or(0));
        match kind {
            0x10 => {
                self.modified = u64_at(content, 8)?;
                // Missing from files made before Windows 2000.
                self.permissions = u32_at(content, 0x34).unwrap_or(0);
            }
            // The list of the file's other records.
            0x20 => {
                self.unclear |= elsewhere;
                let mut at = 0;
                while at < content.len() {
                    let length = usize::from(u16_at(content, at + 4)?);
                    let other = u64_at(content, at + 0x10)?;
                    if length < 0x18 {
                        return None;
                    }
                    if [0x30, 0x80, 0xA0, 0xC0].contains(&u32_at(content, at)?) && !self.others.contains(&other) {
                        self.others.push(other);
                    }
                    at += length;
                }
            }
            0x30 => {
                let units = usize::from(*content.get(0x40)?);
                let name = content.get(0x42..0x42 + 2 * units)?;
                let name = name.as_chunks::<2>().0.iter().map(|&unit| u16::from_le_bytes(unit)).collect();
                self.names.push((u64_at(content, 0)?, content[0x41], name));
            }
            // The contents. Only the first piece says how large they are.
            0x80 if unnamed && !elsewhere => self.size = Some(content.len() as u64),
            0x80 if unnamed && u64_at(attribute, 0x10)? == 0 => self.size = Some(u64_at(attribute, 0x30)?),
            0xC0 if !elsewhere => self.tag = Some(u32_at(content, 0)?),
            _ => {}
        }
        Some(())
    }

    fn finish(self) -> Details {
        let link = self.tag.is_some_and(|tag| tag & NAME_SURROGATE != 0);
        // An 8.3 name on its own is still the file's name, but beside a long one it is only an alias.
        let long = self.names.iter().any(|name| name.1 != DOS_NAME);
        let names = self.names.into_iter().filter(|name| !long || name.1 != DOS_NAME);
        Details {
            names: names.map(|(folder, _, name)| (folder, name)).filter(|(_, name)| !name.is_empty()).collect(),
            size: if link || self.folder { 0 } else { self.size.unwrap_or(0) },
            used: self.used,
            modified: unix_seconds(self.modified),
            is_dir: self.folder && !link,
            permissions: self.permissions,
        }
    }
}

/// How much of the drive an attribute takes. Only contents and lists of folders count, because the rest of a file is in
/// the table itself.
fn on_drive(kind: u32, attribute: &[u8]) -> Option<u64> {
    const PACKED: u16 = 0x80FF;
    // Small contents are in the table too. Of large ones, the first piece says how much all pieces take.
    if ![0x80, 0xA0].contains(&kind) || attribute.get(8) == Some(&0) || u64_at(attribute, 0x10)? != 0 {
        return None;
    }
    // Contents that are compressed or have holes only get part of the space that is set aside for them.
    let is_packed = u16_at(attribute, 0x0C)? & PACKED != 0;
    u64_at(attribute, if is_packed { 0x40 } else { 0x28 })
}

/// The number of the file that a record belongs to, and how much of the drive this record says it takes.
pub(crate) fn used(record: &[u8], number_of_record: u64) -> Option<(u64, u64)> {
    if record.get(..4)? != b"FILE" || u16_at(record, 0x16)? & 1 == 0 {
        return None;
    }
    let base = number(u64_at(record, 0x20)?);
    let mut at = usize::from(u16_at(record, 0x14)?);
    let mut used = 0u64;
    while let Some(kind) = u32_at(record, at)
        && kind != u32::MAX
    {
        let length = u32_at(record, at + 4)? as usize;
        let attribute = record.get(at..at.checked_add(length)?)?;
        if length < 0x18 {
            return None;
        }
        used = used.saturating_add(on_drive(kind, attribute).unwrap_or(0));
        at += length;
    }
    Some((if base == 0 { number_of_record } else { base }, used))
}

/// On the disk, NTFS swaps out the last two bytes of every 512. Windows has normally put them
/// back already, and then this does nothing.
pub(crate) fn restore_sector_ends(record: &mut [u8]) {
    let (Some(at), Some(count)) = (u16_at(record, 4), u16_at(record, 6)) else { return };
    let ends = || (1..usize::from(count)).map(|sector| sector * 512 - 2);
    let Some(mark) = u16_at(record, at.into()) else { return };
    if count < 2 || ends().any(|end| u16_at(record, end) != Some(mark)) {
        return;
    }
    for (i, end) in ends().enumerate() {
        let from = usize::from(at) + 2 * (i + 1);
        if from + 2 <= record.len() {
            record.copy_within(from..from + 2, end);
        }
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const FILE: u64 = 3 << 48 | 100;

    fn attribute(kind: u32, content: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; 0x18];
        bytes[..4].copy_from_slice(&kind.to_le_bytes());
        bytes[0x10..0x14].copy_from_slice(&(content.len() as u32).to_le_bytes());
        bytes[0x14] = 0x18;
        bytes.extend_from_slice(content);
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        let length = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        bytes
    }

    fn basics(permissions: u32) -> Vec<u8> {
        let mut content = vec![0; 0x48];
        content[8..16].copy_from_slice(&(11_644_473_600u64 * 10_000_000 + 50_000_000).to_le_bytes());
        content[0x34..0x38].copy_from_slice(&permissions.to_le_bytes());
        attribute(0x10, &content)
    }

    fn name(folder: u64, space: u8, name: &str) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut content = vec![0; 0x42];
        content[..8].copy_from_slice(&folder.to_le_bytes());
        content[0x40] = units.len() as u8;
        content[0x41] = space;
        content.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
        attribute(0x30, &content)
    }

    fn list(others: &[(u32, u64)]) -> Vec<u8> {
        let entry = |&(kind, other): &(u32, u64)| {
            let mut bytes = vec![0; 0x20];
            bytes[..4].copy_from_slice(&kind.to_le_bytes());
            bytes[4] = 0x20;
            bytes[0x10..0x18].copy_from_slice(&other.to_le_bytes());
            bytes
        };
        attribute(0x20, &others.iter().flat_map(entry).collect::<Vec<_>>())
    }

    fn record(sequence: u16, flags: u16, base: u64, attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![0; 0x38];
        bytes[..4].copy_from_slice(b"FILE");
        bytes[0x10..0x12].copy_from_slice(&sequence.to_le_bytes());
        bytes[0x14] = 0x38;
        bytes[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        bytes[0x20..0x28].copy_from_slice(&base.to_le_bytes());
        attributes.iter().for_each(|attribute| bytes.extend(attribute));
        bytes.extend([0xFF; 8]);
        bytes.resize(1024, 0);
        bytes
    }

    fn find(records: &[(u64, Vec<u8>)]) -> Found {
        let records: HashMap<_, _> = records.iter().cloned().collect();
        look_up(FILE, &mut |number| Ok(records.get(&number).cloned())).unwrap()
    }

    fn details(found: Found) -> Details {
        let Found::File(details) = found else { panic!("{found:?}") };
        details
    }

    fn utf16(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn a_simple_file() {
        let attributes =
            [basics(260), name(5, 2, "LONGNA~1.TXT"), name(5, 1, "long name.txt"), attribute(0x80, b"hello")];
        let found = details(find(&[(100, record(3, 1, 0, &attributes))]));
        let names = vec![(5, utf16("long name.txt"))];
        assert_eq!(found, Details { names, size: 5, used: 0, modified: 5, is_dir: false, permissions: 260 });
    }

    #[test]
    fn folders_and_links() {
        let mut attributes = vec![basics(7), name(5, 3, "f")];
        let folder = details(find(&[(100, record(3, 3, 0, &attributes))]));
        assert_eq!((folder.is_dir, folder.permissions), (true, 7));
        for (tag, is_dir) in [(0xA000_0003u32, false), (0x9000_001A, true)] {
            attributes.truncate(2);
            attributes.push(attribute(0xC0, &tag.to_le_bytes()));
            assert_eq!(details(find(&[(100, record(3, 3, 0, &attributes))])).is_dir, is_dir, "{tag:x}");
        }
    }

    #[test]
    fn gone_or_reused() {
        let attributes = [basics(1), name(5, 1, "x")];
        for bytes in [record(3, 0, 0, &attributes), record(4, 1, 0, &attributes), record(3, 1, 77, &attributes)] {
            assert_eq!(find(&[(100, bytes)]), Found::Gone);
        }
        assert_eq!(find(&[]), Found::Gone);
        assert_eq!(find(&[(100, vec![0; 1024])]), Found::Unclear);
    }

    #[test]
    fn several_records() {
        let other = 9 << 48 | 200;
        let base = record(
            3,
            1,
            0,
            &[basics(1), list(&[(0x10, FILE), (0x30, FILE), (0x30, other), (0x80, other)]), name(5, 1, "a")],
        );
        let mut large = vec![0; 0x48];
        large[0] = 0x80;
        large[4] = 0x48;
        large[8] = 1;
        large[0x30..0x38].copy_from_slice(&12_345_678u64.to_le_bytes());
        // A later piece of the same contents, which must not count.
        let mut later = large.clone();
        later[0x10] = 9;
        later[0x30] = 1;
        large[0x28..0x30].copy_from_slice(&12_349_440u64.to_le_bytes());
        // Another stream, with holes: only what is there counts.
        let mut holes = large.clone();
        holes[9] = 1;
        holes[0x0D] = 0x80;
        holes[0x40..0x48].copy_from_slice(&4096u64.to_le_bytes());
        let part = record(9, 1, FILE, &[name(6, 1, "b"), later, large, holes]);
        assert_eq!(used(&part, 200), Some((100, 12_353_536)));
        assert_eq!(used(&base, 100), Some((100, 0)));
        assert_eq!(used(&record(9, 0, FILE, &[]), 200), None);
        let found = details(find(&[(100, base.clone()), (200, part)]));
        assert_eq!((found.names, found.size), (vec![(5, utf16("a")), (6, utf16("b"))], 12_345_678));
        assert_eq!(found.used, 12_353_536);
        // The other record now belongs to another file, or is gone.
        assert_eq!(find(&[(100, base.clone()), (200, record(10, 1, 55, &[]))]), Found::Unclear);
        assert_eq!(find(&[(100, base)]), Found::Unclear);
    }

    #[test]
    fn damaged_records_do_not_panic() {
        let good = record(3, 1, 0, &[basics(1), list(&[(0x30, FILE)]), name(5, 1, "abc"), attribute(0x80, b"x")]);
        for at in 0..400 {
            find(&[(100, good[..at].to_vec())]);
            used(&good[..at], 100);
            for value in [0, 1, 0x7F, 0xFF] {
                let mut bad = good.clone();
                bad[at] = value;
                restore_sector_ends(&mut bad);
                used(&bad, 100);
                find(&[(100, bad)]);
            }
        }
    }

    #[test]
    fn sector_ends() {
        let mut bytes = vec![0; 1024];
        bytes[4] = 0x30;
        bytes[6] = 3;
        bytes[0x30..0x36].copy_from_slice(&[7, 7, 1, 2, 3, 4]);
        for end in [510, 1022] {
            bytes[end..end + 2].copy_from_slice(&[7, 7]);
        }
        restore_sector_ends(&mut bytes);
        assert_eq!((&bytes[510..512], &bytes[1022..]), (&[1, 2][..], &[3, 4][..]));
        let restored = bytes.clone();
        restore_sector_ends(&mut bytes);
        assert_eq!(bytes, restored);
    }
}
