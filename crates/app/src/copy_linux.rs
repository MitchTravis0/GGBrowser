//! What copying needs from Linux.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, symlink};
use std::path::Path;
use std::sync::atomic::Ordering;

use rustix::fs::{OFlags, XattrFlags};

use crate::actions::system::identity;
use crate::actions::{Content, Identity, Problem, compare};
use crate::jobs::Progress;

/// Nothing if it isn't known.
pub fn free_space(folder: &Path) -> Option<u64> {
    let drive = rustix::fs::statvfs(folder).ok()?;
    // Some, such as those of other computers, say that they have no size.
    (drive.f_blocks > 0).then(|| drive.f_bavail * drive.f_frsize)
}

/// Makes a folder with the same rights as the other one, as far as is usual for new ones.
pub fn make_folder(path: &Path, like: &Path) -> Result<(), Problem> {
    let mode = std::fs::symlink_metadata(like).map_or(0o777, |data| data.mode() & 0o777);
    // Or nothing could be put into it.
    DirBuilder::new().mode(mode | 0o700).create(path)?;
    Ok(())
}

/// Copies to a name that is free, with date, rights and the user's extra data. Says what got lost, if anything.
pub fn copy_file(
    from: &Path,
    to: &Path,
    (who, before): (&Identity, &Content),
    progress: &Progress,
    on_created: &mut dyn FnMut(Identity) -> io::Result<()>,
) -> Result<Option<&'static str>, Problem> {
    // Without waiting, in case a pipe took its place.
    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let source = OpenOptions::new().read(true).custom_flags(flags.bits() as i32).open(from)?;
    let data = source.metadata()?;
    compare(&identity(&data), &data, who, Some(before))?;
    let mut target = OpenOptions::new().write(true).create_new(true).mode(data.mode() & 0o777).open(to)?;
    on_created(identity(&target.metadata()?))?;
    let start = progress.bytes.load(Ordering::Relaxed);
    let mut done = 0;
    loop {
        if progress.is_stopped() {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        // Lets the system copy without going through this program, or share the space, where it can.
        match io::copy(&mut (&source).take(32 << 20), &mut target)? {
            0 => break,
            many => done += many,
        }
        progress.bytes.store(start + done, Ordering::Relaxed);
    }
    let after = source.metadata()?;
    compare(&identity(&after), &after, who, Some(before))?;
    if done != data.len() {
        return Err(Problem::Changed);
    }
    let kept_all = copy_extras(&source, &target);
    if let Ok(modified) = data.modified() {
        target.set_modified(modified)?;
    }
    Ok((!kept_all).then_some("this drive can't keep the extra data that programs stored with it."))
}

/// Such as where it was downloaded from.
fn copy_extras(from: &File, to: &File) -> bool {
    let mut names = vec![0u8; 64 << 10];
    let Ok(size) = rustix::fs::flistxattr(from, &mut names[..]) else { return true };
    let names = names[..size].split(|byte| *byte == 0).filter(|name| name.starts_with(b"user."));
    let mut value = vec![0u8; 64 << 10];
    names
        .map(|name| {
            let size = rustix::fs::fgetxattr(from, name, &mut value[..])?;
            rustix::fs::fsetxattr(to, name, &value[..size], XattrFlags::empty())
        })
        .fold(true, |all, result| all & result.is_ok())
}

/// Copies the link and not what it leads to.
pub fn copy_link(
    from: &Path,
    to: &Path,
    who: &Identity,
    on_created: &mut dyn FnMut(Identity) -> io::Result<()>,
) -> Result<Option<&'static str>, Problem> {
    let leads_to = std::fs::read_link(from)?;
    if identity(&std::fs::symlink_metadata(from)?) != *who {
        return Err(Problem::Replaced);
    }
    symlink(leads_to, to)?;
    on_created(identity(&std::fs::symlink_metadata(to)?))?;
    Ok(None)
}

/// Returns once all of them are on the disk, also their names. They are all on the same one.
pub fn write_through(files: &[&Path]) -> io::Result<()> {
    // One by one, a few are much faster, because the other way also waits for what other programs have written.
    const FEW: usize = 32;
    let folder = |file: &Path| file.parent().unwrap_or(file).to_owned();
    if let ([first, ..], true) = (files, files.len() > FEW) {
        // Even if it may only be read.
        return Ok(rustix::fs::syncfs(File::open(folder(first))?)?);
    }
    for file in files {
        // Without a right to read it, the whole drive has to do.
        match File::open(file) {
            Ok(file) => file.sync_all()?,
            Err(_) => rustix::fs::syncfs(File::open(folder(file))?)?,
        }
    }
    let folders: std::collections::BTreeSet<_> = files.iter().map(|file| folder(file)).collect();
    folders.iter().try_for_each(|folder| File::open(folder)?.sync_all())
}

/// The same after they got their real names.
pub fn write_names(files: &[&Path]) -> io::Result<()> {
    write_through(files)
}

/// Whether the user's extra data arrived, too.
pub fn keeps_extras(from: &Path, to: &Path) -> bool {
    let names = |path: &Path| {
        let mut names = vec![0u8; 64 << 10];
        let size = rustix::fs::llistxattr(path, &mut names[..]).unwrap_or(0);
        let names = names[..size].split(|byte| *byte == 0).filter(|name| name.starts_with(b"user."));
        names.map(<[u8]>::to_vec).collect::<std::collections::BTreeSet<_>>()
    };
    names(from).is_subset(&names(to))
}
