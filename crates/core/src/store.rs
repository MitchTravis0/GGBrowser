//! Saved form of the index.
//!
//! Little-endian: magic, version, entry count, name bytes, the arrays, the names, then a CRC-32
//! of everything before it. Folded names are rebuilt on load. A file that fails any check is
//! rejected, and the caller is expected to rebuild the index.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

use crc32fast::Hasher;

use crate::index::{DIR, HIDDEN, Index, LOST, NO_PARENT, bad_links};
use crate::live::Live;

const MAGIC: [u8; 8] = *b"GGBINDEX";
const VERSION: u32 = 2;
const HEADER: u64 = 8 + 4 + 4 + 4;
const CHECKSUM: u64 = 4;
const LIVE_MAGIC: [u8; 8] = *b"GGB_LIVE";
const LIVE_VERSION: u32 = 2;
/// Magic, version, and the lengths of the index, the list of waiting entries, and the note.
const LIVE_HEADER: u64 = 8 + 4 + 8 + 4 + 4;
/// Name end, parent, size, size on the drive, modified and flags.
const PER_ENTRY: u64 = 4 + 4 + 8 + 8 + 8 + 1;

#[derive(Debug)]
pub enum LoadError {
    Io(io::Error),
    /// Not an index file, or one from a different version.
    Unsupported,
    Damaged,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "can't read the index: {error}"),
            Self::Unsupported => f.write_str("not an index file this version can read"),
            Self::Damaged => f.write_str("the index file is damaged"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<io::Error> for LoadError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl Index {
    /// Saves to a temporary file beside `path`, then swaps it in, so that a crash can't leave a
    /// half-written index behind.
    ///
    /// Refuses an index that has changed, until it is compacted and nothing in it is waiting.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if self.flags.iter().any(|flags| flags & HIDDEN != 0) {
            return Err(io::Error::other("this index has entries that are gone or lost"));
        }
        save_as(path, |writer| self.write_to(writer))
    }

    pub fn load(path: &Path) -> Result<Self, LoadError> {
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        Self::read_from(file, length)
    }

    fn write_to(&self, writer: impl Write) -> io::Result<()> {
        let mut out = Summed { inner: writer, sum: Hasher::new() };
        out.write_all(&MAGIC)?;
        // Both counts fit in 32 bits: the builder refuses anything larger.
        for value in [VERSION, self.len() as u32, self.names.len() as u32] {
            out.write_all(&value.to_le_bytes())?;
        }
        write_array(&mut out, &self.name_at[1..], u32::to_le_bytes)?;
        write_array(&mut out, &self.parents, u32::to_le_bytes)?;
        write_array(&mut out, &self.sizes, u64::to_le_bytes)?;
        write_array(&mut out, &self.used, u64::to_le_bytes)?;
        write_array(&mut out, &self.modified, i64::to_le_bytes)?;
        // What is lost is worked out again when loading a live index.
        write_array(&mut out, &self.flags, |flags| [flags & !LOST])?;
        out.write_all(&self.names)?;
        let sum = out.sum.finalize();
        out.inner.write_all(&sum.to_le_bytes())?;
        out.inner.flush()
    }

    fn read_from(reader: impl Read, length: u64) -> Result<Self, LoadError> {
        let mut input = Summed { inner: reader, sum: Hasher::new() };
        if length < HEADER + CHECKSUM {
            return Err(LoadError::Unsupported);
        }
        let magic: [u8; 8] = read_bytes(&mut input)?;
        let version = u32::from_le_bytes(read_bytes(&mut input)?);
        if magic != MAGIC || version != VERSION {
            return Err(LoadError::Unsupported);
        }
        let count = u32::from_le_bytes(read_bytes(&mut input)?);
        let name_bytes = u32::from_le_bytes(read_bytes(&mut input)?);
        // Check the length before trusting the counts with an allocation.
        if length != HEADER + u64::from(count) * PER_ENTRY + u64::from(name_bytes) + CHECKSUM {
            return Err(LoadError::Damaged);
        }

        let n = count as usize;
        let mut name_at = Vec::with_capacity(n + 1);
        name_at.push(0);
        read_array(&mut input, n, &mut name_at, u32::from_le_bytes)?;
        let mut index = Self {
            names: Vec::new(),
            name_at,
            folded: Vec::new(),
            folded_at: Vec::new(),
            parents: Vec::with_capacity(n),
            sizes: Vec::with_capacity(n),
            used: Vec::with_capacity(n),
            modified: Vec::with_capacity(n),
            flags: vec![0; n],
        };
        read_array(&mut input, n, &mut index.parents, u32::from_le_bytes)?;
        read_array(&mut input, n, &mut index.sizes, u64::from_le_bytes)?;
        read_array(&mut input, n, &mut index.used, u64::from_le_bytes)?;
        read_array(&mut input, n, &mut index.modified, i64::from_le_bytes)?;
        input.read_exact(&mut index.flags)?;
        index.names = vec![0; name_bytes as usize];
        input.read_exact(&mut index.names)?;
        let sum = input.sum.finalize();
        if u32::from_le_bytes(read_bytes(&mut input.inner)?) != sum {
            return Err(LoadError::Damaged);
        }

        // The checksum catches accidents. These checks keep a wrong but intact file from
        // breaking the rules that search relies on.
        let ordered = index.name_at.windows(2).all(|span| span[0] < span[1]);
        let sound = ordered
            && index.name_at[n] == name_bytes
            && !index.names.contains(&0)
            && index.flags.iter().all(|&flags| flags & !DIR == 0)
            && bad_links(&index.parents, &index.flags).is_empty();
        if !sound {
            return Err(LoadError::Damaged);
        }
        index.fold_names().map_err(|_| LoadError::Damaged)?;
        Ok(index)
    }
}

impl Live {
    /// Saves the index with everything needed to go on changing it, in the same safe way as
    /// `Index::save`. `note` is for the caller, such as the place in a change journal.
    ///
    /// Entries that are gone can't be saved, so call `compact` first.
    pub fn save(&self, path: &Path, note: &[u8]) -> io::Result<()> {
        save_as(path, |writer| self.write_to(note, writer))
    }

    /// Also returns the note.
    pub fn load(path: &Path) -> Result<(Self, Vec<u8>), LoadError> {
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        Self::read_from(BufReader::with_capacity(1 << 20, file), length)
    }

    fn write_to(&self, note: &[u8], writer: impl Write) -> io::Result<()> {
        let index = self.index();
        let waiting = self.waiting_entries();
        let index_bytes = HEADER + index.len() as u64 * PER_ENTRY + index.names.len() as u64 + CHECKSUM;
        let note_bytes = u32::try_from(note.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        let mut out = Summed { inner: writer, sum: Hasher::new() };
        out.write_all(&LIVE_MAGIC)?;
        out.write_all(&LIVE_VERSION.to_le_bytes())?;
        out.write_all(&index_bytes.to_le_bytes())?;
        out.write_all(&(waiting.len() as u32).to_le_bytes())?;
        out.write_all(&note_bytes.to_le_bytes())?;
        index.write_to(&mut out)?;
        write_array(&mut out, self.files(), u64::to_le_bytes)?;
        for (id, folder) in waiting {
            out.write_all(&id.to_le_bytes())?;
            out.write_all(&folder.to_le_bytes())?;
        }
        out.write_all(note)?;
        let sum = out.sum.finalize();
        out.inner.write_all(&sum.to_le_bytes())?;
        out.inner.flush()
    }

    fn read_from(reader: impl Read, length: u64) -> Result<(Self, Vec<u8>), LoadError> {
        let mut input = Summed { inner: reader, sum: Hasher::new() };
        if length < LIVE_HEADER {
            return Err(LoadError::Unsupported);
        }
        let magic: [u8; 8] = read_bytes(&mut input)?;
        let version = u32::from_le_bytes(read_bytes(&mut input)?);
        if magic != LIVE_MAGIC || version != LIVE_VERSION {
            return Err(LoadError::Unsupported);
        }
        let index_bytes = u64::from_le_bytes(read_bytes(&mut input)?);
        let waiting_count = u32::from_le_bytes(read_bytes(&mut input)?);
        let note_bytes = u32::from_le_bytes(read_bytes(&mut input)?);
        // Nothing here may ask for more memory than the file is long.
        if index_bytes > length {
            return Err(LoadError::Damaged);
        }
        let index = Index::read_from(&mut input, index_bytes).map_err(|error| match error {
            LoadError::Unsupported => LoadError::Damaged,
            error => error,
        })?;
        let rest = 8 * index.len() as u64 + 12 * u64::from(waiting_count) + u64::from(note_bytes) + CHECKSUM;
        if length != LIVE_HEADER + index_bytes + rest {
            return Err(LoadError::Damaged);
        }
        let mut files = Vec::with_capacity(index.len());
        read_array(&mut input, index.len(), &mut files, u64::from_le_bytes)?;
        let mut waiting = Vec::with_capacity(waiting_count as usize);
        for _ in 0..waiting_count {
            waiting.push((u32::from_le_bytes(read_bytes(&mut input)?), u64::from_le_bytes(read_bytes(&mut input)?)));
        }
        let mut note = vec![0; note_bytes as usize];
        input.read_exact(&mut note)?;
        let sum = input.sum.finalize();
        let sound = waiting.iter().all(|&(id, _)| index.parents.get(id as usize) == Some(&NO_PARENT));
        if u32::from_le_bytes(read_bytes(&mut input.inner)?) != sum || !sound {
            return Err(LoadError::Damaged);
        }
        Ok((Self::new(index, files, &waiting), note))
    }
}

/// Writes to a temporary file beside `path`, then swaps it in, so that a crash can't leave a
/// half-written file behind.
fn save_as(path: &Path, write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let result = File::create(&temporary).and_then(|file| {
        let mut writer = BufWriter::with_capacity(1 << 20, file);
        write(&mut writer)?;
        writer.into_inner()?.sync_all()?;
        fs::rename(&temporary, path)
    });
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Keeps a checksum of everything that passes through.
struct Summed<T> {
    inner: T,
    sum: Hasher,
}

impl<T: Write> Write for Summed<T> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.sum.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<T: Read> Read for Summed<T> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(bytes)?;
        self.sum.update(&bytes[..read]);
        Ok(read)
    }
}

fn read_bytes<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Values converted at a time.
const BATCH: usize = 8192;

fn write_array<T: Copy, const N: usize>(
    out: &mut impl Write,
    values: &[T],
    encode: fn(T) -> [u8; N],
) -> io::Result<()> {
    let mut buffer = Vec::with_capacity(BATCH * N);
    for batch in values.chunks(BATCH) {
        buffer.clear();
        for &value in batch {
            buffer.extend_from_slice(&encode(value));
        }
        out.write_all(&buffer)?;
    }
    Ok(())
}

fn read_array<T, const N: usize>(
    input: &mut impl Read,
    count: usize,
    values: &mut Vec<T>,
    decode: fn([u8; N]) -> T,
) -> io::Result<()> {
    let mut buffer = vec![0; BATCH * N];
    let mut left = count;
    while left > 0 {
        let batch = left.min(BATCH);
        let bytes = &mut buffer[..batch * N];
        input.read_exact(bytes)?;
        values.extend(bytes.as_chunks::<N>().0.iter().map(|&chunk| decode(chunk)));
        left -= batch;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::index::{Entry, IndexBuilder};
    use crate::live::{Change, Name};

    fn sample() -> Vec<u8> {
        let mut builder = IndexBuilder::default();
        for (name, parent, is_dir) in
            [("C:", None, true), ("Docs", Some(0), true), ("a.txt", Some(1), false), ("é", Some(1), false)]
        {
            let entry = Entry { name: name.as_bytes(), parent, size: 7, used: 7, modified: -5, is_dir };
            builder.push(entry).unwrap();
        }
        let mut bytes = Vec::new();
        builder.finish().unwrap().0.write_to(&mut bytes).unwrap();
        bytes
    }

    fn read(bytes: &[u8]) -> Result<Index, LoadError> {
        Index::read_from(bytes, bytes.len() as u64)
    }

    #[test]
    fn round_trip() {
        let bytes = sample();
        let index = read(&bytes).unwrap();
        assert_eq!(index.path(2, b'\\'), br"C:\Docs\a.txt");
        assert_eq!((index.size(3), index.modified(3), index.is_dir(3)), (7, -5, false));
        let mut again = Vec::new();
        index.write_to(&mut again).unwrap();
        assert_eq!(again, bytes);
    }

    #[test]
    fn empty_index() {
        let mut bytes = Vec::new();
        IndexBuilder::default().finish().unwrap().0.write_to(&mut bytes).unwrap();
        assert!(read(&bytes).unwrap().is_empty());
    }

    #[test]
    fn damage_is_rejected() {
        let good = sample();
        for length in 0..good.len() {
            assert!(read(&good[..length]).is_err());
        }
        for at in 0..good.len() {
            for bit in 0..8 {
                let mut bad = good.clone();
                bad[at] ^= 1 << bit;
                assert!(read(&bad).is_err(), "byte {at} bit {bit}");
            }
        }
    }

    /// With a corrected checksum, a wrong file must still be rejected or be safe to use.
    #[test]
    fn damage_with_a_valid_checksum_is_safe() {
        let good = sample();
        let body = good.len() - CHECKSUM as usize;
        let (mut accepted, mut rejected) = (0, 0);
        for at in 0..body {
            for value in 0..=255 {
                let mut bad = good.clone();
                bad[at] = value;
                let sum = crc32fast::hash(&bad[..body]);
                bad[body..].copy_from_slice(&sum.to_le_bytes());
                let Ok(index) = read(&bad) else {
                    rejected += 1;
                    continue;
                };
                accepted += 1;
                for text in ["", "a", r"under:c:\docs", "ext:txt size:7"] {
                    let results = index.search(&text.parse().unwrap(), 10, &AtomicBool::new(false)).unwrap();
                    for id in results.ids {
                        index.path(id, b'/');
                    }
                }
            }
        }
        assert!(accepted > 0 && rejected > 0);
    }

    #[test]
    fn save_replaces_and_leaves_nothing_behind() {
        let folder = std::env::temp_dir().join(format!("ggb-store-test-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let path = folder.join("index.ggb");
        fs::write(&path, "old").unwrap();
        assert!(matches!(Index::load(&path), Err(LoadError::Unsupported)));
        read(&sample()).unwrap().save(&path).unwrap();
        assert_eq!(Index::load(&path).unwrap().len(), 4);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::remove_dir_all(&folder).unwrap();
    }

    fn live_sample() -> Vec<u8> {
        let index = read(&sample()).unwrap();
        let mut live = Live::new(index, vec![5, 6, 7, 8], &[]);
        let name = |folder, name: &[u8]| vec![Name { folder: Some(folder), name: name.to_vec() }];
        let change = |file, names, is_dir| Change { file, names, size: 1, used: 1, modified: 2, is_dir };
        live.apply(&[
            change(20, name(99, b"waits"), true),
            change(21, name(20, b"inside it"), false),
            change(7, vec![], false),
        ])
        .unwrap();
        live.compact();
        let mut bytes = Vec::new();
        live.write_to(b"note", &mut bytes).unwrap();
        bytes
    }

    fn read_live(bytes: &[u8]) -> Result<(Live, Vec<u8>), LoadError> {
        Live::read_from(bytes, bytes.len() as u64)
    }

    fn count(live: &Live) -> usize {
        live.index().search(&"".parse().unwrap(), 0, &AtomicBool::new(false)).unwrap().total
    }

    #[test]
    fn live_round_trip() {
        let bytes = live_sample();
        let (mut live, note) = read_live(&bytes).unwrap();
        assert_eq!((note.as_slice(), live.count(), live.waiting(), count(&live)), (&b"note"[..], 5, 1, 3));
        let mut again = Vec::new();
        live.write_to(&note, &mut again).unwrap();
        assert_eq!(again, bytes);
        // What was waiting is still found once its folder comes.
        let names = vec![Name { folder: Some(5), name: b"late".to_vec() }];
        live.apply(&[Change { file: 99, names, size: 0, used: 0, modified: 0, is_dir: true }]).unwrap();
        assert_eq!((live.waiting(), count(&live)), (0, 6));
    }

    #[test]
    fn damaged_live_index() {
        let good = live_sample();
        for length in 0..good.len() {
            assert!(read_live(&good[..length]).is_err());
        }
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0x10;
            assert!(read_live(&bad).is_err(), "byte {at}");
            // With corrected checksums it may load, but must be safe.
            let index_end = LIVE_HEADER as usize + u64::from_le_bytes(good[12..20].try_into().unwrap()) as usize;
            for (start, end) in [(LIVE_HEADER as usize, index_end), (0, good.len())] {
                let sum = crc32fast::hash(&bad[start..end - 4]);
                bad[end - 4..end].copy_from_slice(&sum.to_le_bytes());
            }
            if let Ok((mut live, _)) = read_live(&bad) {
                count(&live);
                live.compact();
            }
        }
    }
}
