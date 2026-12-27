//! Writes ZIP files on all cores.
//!
//! The library that reads them can only use one core for one file, or needs the whole file in memory. Here, one thread
//! reads 1 MB after the other, the others compress them, and this one writes them in order. Deflate allows that: each
//! part ends at a whole byte, and looks to a reader like the next block of the same stream.

use std::io::{self, Seek, SeekFrom, Write};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};

use aes::Aes256;
use aes::cipher::{Block, BlockCipherEncrypt, KeyInit};
use flate2::{Compress, Compression, Crc, FlushCompress, Status};
use hmac::{Hmac, Mac};
use sha1::Sha1;

use crate::pack::{Bad, PART, Shared, Source, What};
use crate::text;

const STORED: u16 = 0;
const DEFLATED: u16 = 8;
const ENCRYPTED: u16 = 99;
/// From this size on, a file gets the longer fields. Some way below 4 GB, because encryption adds a little.
const LARGE: u64 = 0xFFFF_0000;
const MOST: u32 = u32::MAX;
/// What encryption adds: the salt, a check of the password, and a seal.
const AROUND: u64 = 16 + 2 + 10;

/// A part of a file that waits to be compressed.
struct Job {
    data: Vec<u8>,
    is_last: bool,
    is_stored: bool,
    done: Sender<Part>,
}

struct Part {
    data: Vec<u8>,
    crc: Crc,
    is_last: bool,
}

/// What the reading thread says, in the order of the archive.
enum Next {
    /// The number of the source, and how large it is now.
    File(usize, u64),
    Part(Receiver<Part>),
}

/// Something in the list at the end.
struct Listed {
    name: Vec<u8>,
    method: u16,
    /// That of the content, if it is encrypted.
    inner: u16,
    crc: u32,
    packed: u64,
    size: u64,
    at: u64,
    mode: u32,
    is_dir: bool,
    seconds: i64,
}

pub(crate) fn write<W: Write + Seek>(
    out: W,
    sources: &[Source],
    password: &str,
    threads: usize,
    shared: &Shared,
    show: &dyn Fn(),
) -> Result<W, Bad> {
    let mut zip = Zip { out, at: 0, list: Vec::new(), password };
    let (to_pack, jobs) = channel::<Job>();
    let jobs = Mutex::new(jobs);
    // Also limits how much is in memory at once.
    let (to_write, next) = sync_channel(threads * 3);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| pack_parts(&jobs));
        }
        let reading = scope.spawn(move || read(sources, shared, &to_pack, &to_write));
        let written = zip.write_all(sources, next, shared, show);
        // It ends when nobody listens any more.
        let was_read = reading.join().unwrap_or_else(|_| Err(Bad::Io(io::Error::other("reading failed"))));
        // The reason is with the one that failed first, and the other only saw the end.
        match (was_read, written) {
            (Err(Bad::Ended), Err(why)) | (Err(why), _) | (Ok(()), Err(why)) => Err(why),
            (Ok(()), Ok(())) => Ok(()),
        }
    })?;
    zip.finish().map_err(Bad::Io)?;
    Ok(zip.out)
}

fn read(
    sources: &[Source],
    shared: &Shared,
    to_pack: &Sender<Job>,
    to_write: &std::sync::mpsc::SyncSender<Next>,
) -> Result<(), Bad> {
    let send = |next| to_write.send(next).map_err(|_| Bad::Ended);
    let give = |data, is_last, is_stored| {
        let (done, part) = channel();
        to_pack.send(Job { data, is_last, is_stored, done }).map_err(|_| Bad::Ended)?;
        send(Next::Part(part))
    };
    for (at, source) in sources.iter().enumerate() {
        match &source.what {
            What::Folder => send(Next::File(at, 0))?,
            What::Link(target) => {
                send(Next::File(at, target.len() as u64))?;
                give(target.clone(), true, true)?;
            }
            What::File => {
                let Some(mut reader) = shared.open(at, source, || {}) else { continue };
                send(Next::File(at, reader.left()))?;
                while reader.left() > 0 {
                    let data = reader.part(PART)?;
                    give(data, reader.left() == 0, source.is_packed)?;
                }
            }
        }
    }
    Ok(())
}

fn pack_parts(jobs: &Mutex<Receiver<Job>>) {
    let mut normal = Compress::new(Compression::new(6), false);
    let mut fast = Compress::new(Compression::fast(), false);
    let mut none = Compress::new(Compression::none(), false);
    loop {
        // Only held while waiting for the next one.
        let Ok(Ok(job)) = jobs.lock().map(|jobs| jobs.recv()) else { return };
        let mut crc = Crc::new();
        crc.update(&job.data);
        let data = if job.is_stored {
            job.data
        } else {
            // Trying it with a small piece saves the time for all of it.
            let middle = job.data.len() / 2;
            let is_hopeless = job.data.len() >= 128 << 10 && {
                let piece = &job.data[middle..middle + (16 << 10)];
                deflate(&mut fast, piece, true).len() * 100 > piece.len() * 98
            };
            deflate(if is_hopeless { &mut none } else { &mut normal }, &job.data, job.is_last)
        };
        // Fails if it was stopped.
        let _ = job.done.send(Part { data, crc, is_last: job.is_last });
    }
}

fn deflate(with: &mut Compress, data: &[u8], is_last: bool) -> Vec<u8> {
    with.reset();
    let mut packed = Vec::with_capacity(data.len() / 2 + 1024);
    let flush = if is_last { FlushCompress::Finish } else { FlushCompress::Sync };
    loop {
        if packed.capacity() - packed.len() < 1024 {
            packed.reserve(packed.len().max(4096));
        }
        let rest = &data[with.total_in() as usize..];
        let status = with.compress_vec(rest, &mut packed, flush);
        let is_done = match status {
            Ok(Status::StreamEnd) => true,
            // With space left, there is nothing more to come.
            Ok(_) => !is_last && with.total_in() as usize == data.len() && packed.len() < packed.capacity(),
            Err(_) => unreachable!("only happens with wrong arguments"),
        };
        if is_done {
            return packed;
        }
    }
}

struct Zip<'a, W> {
    out: W,
    at: u64,
    list: Vec<Listed>,
    password: &'a str,
}

impl<W: Write + Seek> Zip<'_, W> {
    fn write_all(
        &mut self,
        sources: &[Source],
        next: Receiver<Next>,
        shared: &Shared,
        show: &dyn Fn(),
    ) -> Result<(), Bad> {
        let mut next = next.into_iter();
        while let Some(one) = next.next() {
            let Next::File(at, size) = one else { return Err(Bad::Ended) };
            let mut parts = 0;
            let more = || {
                if shared.is_stopped() {
                    return Err(Bad::Stopped);
                }
                parts += 1;
                show();
                match next.next() {
                    Some(Next::Part(part)) => part.recv().map_err(|_| Bad::Ended),
                    _ => Err(Bad::Ended),
                }
            };
            self.add(&sources[at], size, more)?;
            shared.one_done();
        }
        Ok(())
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), Bad> {
        self.out.write_all(bytes).map_err(Bad::Io)?;
        self.at += bytes.len() as u64;
        Ok(())
    }

    fn add(&mut self, source: &Source, size: u64, mut more: impl FnMut() -> Result<Part, Bad>) -> Result<(), Bad> {
        let is_dir = source.what == What::Folder;
        let is_stored = size == 0 || source.is_packed || source.what != What::File;
        let inner = if is_stored { STORED } else { DEFLATED };
        // Nothing in an empty file is secret.
        let mut lock = match self.password {
            "" => None,
            _ if size == 0 => None,
            password => Some(Lock::new(password).map_err(Bad::Io)?),
        };
        let mut name = source.name.clone();
        name.extend(is_dir.then_some(b'/'));
        let mut one = Listed {
            name,
            method: if lock.is_some() { ENCRYPTED } else { inner },
            inner,
            crc: 0,
            packed: 0,
            size,
            at: self.at,
            mode: source.mode,
            is_dir,
            seconds: source.seconds(),
        };
        if size == 0 {
            self.put(&one.header(false))?;
            self.list.push(one);
            return Ok(());
        }
        let is_large = size >= LARGE;
        let around = if lock.is_some() { AROUND } else { 0 };
        let mut part = more()?;
        let mut crc = Crc::new();
        crc.combine(&part.crc);
        // If this is all of it, the header is right at once. Otherwise it is written again at the end.
        let is_small = part.is_last;
        one.packed = part.data.len() as u64 + around;
        one.crc = if lock.is_some() { 0 } else { crc.sum() };
        self.put(&one.header(is_large))?;
        let start = self.at;
        if let Some(lock) = &lock {
            self.put(&lock.start)?;
        }
        loop {
            if let Some(lock) = &mut lock {
                lock.close(&mut part.data);
            }
            self.put(&part.data)?;
            if part.is_last {
                break;
            }
            part = more()?;
            crc.combine(&part.crc);
        }
        if let Some(lock) = &mut lock {
            let seal = lock.seal();
            self.put(&seal)?;
        }
        if !is_small {
            one.packed = self.at - start;
            // With extra numbers, the seal is what protects it. The checksum would tell something about the content.
            one.crc = if lock.is_some() { 0 } else { crc.sum() };
            if !is_large && one.packed >= u64::from(MOST) {
                return Err(Bad::Io(io::Error::other("a file became too large")));
            }
            let header = one.header(is_large);
            self.out.seek(SeekFrom::Start(one.at)).map_err(Bad::Io)?;
            self.out.write_all(&header).map_err(Bad::Io)?;
            self.out.seek(SeekFrom::Start(self.at)).map_err(Bad::Io)?;
        }
        self.list.push(one);
        Ok(())
    }

    /// The list of all files at the end.
    fn finish(&mut self) -> io::Result<()> {
        let start = self.at;
        let mut size = 0;
        for one in &self.list {
            let bytes = one.listed();
            self.out.write_all(&bytes)?;
            size += bytes.len() as u64;
        }
        let count = self.list.len() as u64;
        let mut end = Vec::new();
        if count >= 0xFFFF || start >= u64::from(MOST) || size >= u64::from(MOST) {
            put(&mut end, &[&0x0606_4B50_u32.to_le_bytes(), &44_u64.to_le_bytes()]);
            put(&mut end, &[&MADE_BY.to_le_bytes(), &45_u16.to_le_bytes(), &[0; 8]]);
            put(&mut end, &[count, count, size, start].map(u64::to_le_bytes).each_ref().map(|one| &one[..]));
            put(&mut end, &[&0x0706_4B50_u32.to_le_bytes(), &[0; 4], &(start + size).to_le_bytes()]);
            put(&mut end, &[&1_u32.to_le_bytes()]);
        }
        let count = u16::try_from(count).unwrap_or(u16::MAX).to_le_bytes();
        put(&mut end, &[&0x0605_4B50_u32.to_le_bytes(), &[0; 4], &count, &count]);
        put(&mut end, &[&short(size).to_le_bytes(), &short(start).to_le_bytes(), &[0; 2]]);
        self.out.write_all(&end)
    }
}

/// By a Unix system, so that the rights of files count. By version 6.3 of the format.
const MADE_BY: u16 = 3 << 8 | 63;

fn put(bytes: &mut Vec<u8>, parts: &[&[u8]]) {
    parts.iter().for_each(|part| bytes.extend_from_slice(part));
}

/// The most that fits means that the real one is in the longer field.
fn short(number: u64) -> u32 {
    u32::try_from(number).unwrap_or(MOST)
}

impl Listed {
    /// From the version to the checksum, which is the same in both places.
    fn common(&self, is_large: bool) -> Vec<u8> {
        let version: u16 = if self.method == ENCRYPTED { 51 } else { [20, 45][usize::from(is_large)] };
        // The name is in UTF-8.
        let flags: u16 = 1 << 11 | u16::from(self.method == ENCRYPTED);
        let (time, date) = dos(self.seconds);
        let mut bytes = Vec::new();
        for number in [version, flags, self.method, time, date] {
            bytes.extend(number.to_le_bytes());
        }
        bytes.extend(self.crc.to_le_bytes());
        bytes
    }

    /// The date without a time zone, and how it is encrypted.
    fn extra(&self) -> Vec<u8> {
        let mut extra = Vec::new();
        if let Ok(seconds) = u32::try_from(self.seconds)
            && seconds <= i32::MAX as u32
        {
            put(&mut extra, &[b"UT\x05\0\x01", &seconds.to_le_bytes()]);
        }
        if self.method == ENCRYPTED {
            put(&mut extra, &[b"\x01\x99\x07\0\x02\0AE\x03", &self.inner.to_le_bytes()]);
        }
        extra
    }

    /// What comes before the content.
    fn header(&self, is_large: bool) -> Vec<u8> {
        let mut extra = Vec::new();
        if is_large {
            put(&mut extra, &[b"\x01\0\x10\0", &self.size.to_le_bytes(), &self.packed.to_le_bytes()]);
        }
        extra.extend(self.extra());
        let sizes = if is_large { [MOST; 2] } else { [short(self.packed), short(self.size)] };
        let mut bytes = b"PK\x03\x04".to_vec();
        put(&mut bytes, &[&self.common(is_large), &sizes[0].to_le_bytes(), &sizes[1].to_le_bytes()]);
        put(&mut bytes, &[&(self.name.len() as u16).to_le_bytes(), &(extra.len() as u16).to_le_bytes()]);
        put(&mut bytes, &[&self.name, &extra]);
        bytes
    }

    /// The line in the list.
    fn listed(&self) -> Vec<u8> {
        let numbers = [self.size, self.packed, self.at];
        let long: Vec<u8> =
            numbers.iter().filter(|one| **one >= u64::from(MOST)).flat_map(|one| one.to_le_bytes()).collect();
        let mut extra = Vec::new();
        if !long.is_empty() {
            put(&mut extra, &[&[1, 0], &(long.len() as u16).to_le_bytes(), &long]);
        }
        extra.extend(self.extra());
        let mut bytes = b"PK\x01\x02".to_vec();
        put(&mut bytes, &[&MADE_BY.to_le_bytes(), &self.common(!long.is_empty())]);
        put(&mut bytes, &[&short(self.packed).to_le_bytes(), &short(self.size).to_le_bytes()]);
        put(&mut bytes, &[&(self.name.len() as u16).to_le_bytes(), &(extra.len() as u16).to_le_bytes(), &[0; 6]]);
        let attributes = self.mode << 16 | if self.is_dir { 0x10 } else { 0 };
        put(&mut bytes, &[&attributes.to_le_bytes(), &short(self.at).to_le_bytes(), &self.name, &extra]);
        bytes
    }
}

/// Time and date on the clock on the wall, to two seconds.
fn dos(seconds: i64) -> (u16, u16) {
    let seconds = crate::process::local_time(seconds);
    let (year, month, day) = text::date_of(seconds.div_euclid(86_400));
    let of_day = seconds.rem_euclid(86_400);
    match year {
        ..1980 => (0, 1 << 5 | 1),
        1980..=2107 => {
            let time = (of_day / 3600) << 11 | (of_day / 60 % 60) << 5 | (of_day % 60 / 2);
            (time as u16, ((year - 1980) << 9 | month << 5 | day) as u16)
        }
        _ => (0, 127 << 9 | 12 << 5 | 31),
    }
}

/// Encrypts one file as WinZip specified it: AES-256 that counts from 1, with the lowest byte first, and a seal over
/// the result.
struct Lock {
    cipher: Aes256,
    mac: Hmac<Sha1>,
    /// Salt and check of the password.
    start: Vec<u8>,
    count: u128,
    /// What is left of the last block of the key stream.
    rest: Vec<u8>,
}

impl Lock {
    fn new(password: &str) -> io::Result<Self> {
        let mut salt = [0; 16];
        getrandom::fill(&mut salt).map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Self::with_salt(password, &salt))
    }

    fn with_salt(password: &str, salt: &[u8; 16]) -> Self {
        let mut keys = [0; 66];
        pbkdf2::pbkdf2_hmac::<Sha1>(password.as_bytes(), salt, 1000, &mut keys);
        let cipher = Aes256::new_from_slice(&keys[..32]).expect("32 bytes are right");
        let mac = Hmac::new_from_slice(&keys[32..64]).expect("any length is right");
        Self { cipher, mac, start: [&salt[..], &keys[64..]].concat(), count: 1, rest: Vec::new() }
    }

    fn close(&mut self, data: &mut [u8]) {
        let (old, new) = data.split_at_mut(self.rest.len().min(data.len()));
        let count = old.len();
        for (byte, key) in old.iter_mut().zip(self.rest.drain(..count)) {
            *byte ^= key;
        }
        // Several blocks at once are much faster.
        for piece in new.chunks_mut(64 * 16) {
            let mut keys: Vec<Block<Aes256>> = Vec::with_capacity(64);
            for _ in 0..piece.len().div_ceil(16) {
                keys.push(self.count.to_le_bytes().into());
                self.count += 1;
            }
            self.cipher.encrypt_blocks(&mut keys);
            let mut keys = keys.iter().flatten().copied();
            for (byte, key) in piece.iter_mut().zip(&mut keys) {
                *byte ^= key;
            }
            // Only the last piece can leave some.
            self.rest.extend(keys);
        }
        self.mac.update(data);
    }

    fn seal(&mut self) -> Vec<u8> {
        self.mac.clone().finalize().into_bytes()[..10].to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encryption_does_not_depend_on_the_parts() {
        let salt = [7; 16];
        let data: Vec<u8> = (0..5000_u32).map(|one| (one * 7) as u8).collect();
        let mut whole = data.clone();
        let mut lock = Lock::with_salt("secret", &salt);
        lock.close(&mut whole);
        let seal = lock.seal();
        for size in [1, 15, 16, 17, 1000, 1024, 1025, 4999] {
            let mut lock = Lock::with_salt("secret", &salt);
            let mut parts = data.clone();
            parts.chunks_mut(size).for_each(|part| lock.close(part));
            assert!(parts == whole && lock.seal() == seal, "{size}");
        }
    }

    #[test]
    fn parts_make_one_stream() {
        use std::io::Read;
        let text: Vec<u8> = (0..400_000_u32).flat_map(|one| (one / 7 % 1000).to_string().into_bytes()).collect();
        let mut with = Compress::new(Compression::new(6), false);
        for size in [1, 4096, 100_000, 1 << 20, text.len()] {
            let data = &text[..text.len().min(size * 5)];
            let mut parts = data.chunks(size).peekable();
            let mut packed = Vec::new();
            while let Some(part) = parts.next() {
                packed.extend(deflate(&mut with, part, parts.peek().is_none()));
            }
            let mut back = Vec::new();
            flate2::read::DeflateDecoder::new(&packed[..]).read_to_end(&mut back).unwrap();
            assert!(back == data, "{size}");
        }
    }

    /// More than the short list can count.
    #[test]
    fn very_many() {
        use std::sync::atomic::Ordering;
        let sources: Vec<_> = (0..70_000).map(|number| Source::folder(&format!("folder {number}"))).collect();
        let progress = crate::jobs::Progress::default();
        let out = io::Cursor::new(Vec::new());
        let out = write(out, &sources, "secret", 2, &Shared::new(&progress), &|| {}).unwrap();
        assert_eq!(progress.done.load(Ordering::Relaxed), 70_000);
        let mut zip = zip::ZipArchive::new(out).unwrap();
        assert_eq!(zip.len(), 70_000);
        assert!(zip.by_index(69_999).unwrap().is_dir());
    }

    #[test]
    fn dates() {
        assert_eq!(dos(0), (0, 0x21));
        assert_eq!(dos(i64::from(u32::MAX) * 2), (0, 127 << 9 | 12 << 5 | 31));
    }
}
