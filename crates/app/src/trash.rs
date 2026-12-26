//! Moves things to the trash and back. Nothing here deletes a file's content.

use std::collections::HashSet;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};

use crate::actions::{Content, Identity, Problem, content, patiently, system};
use crate::folder::seconds;

/// What the list said about it when the user chose it.
#[derive(Clone, Debug)]
pub struct Chosen {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    /// In seconds since 1970.
    pub modified: Option<i64>,
    /// If it has been looked up already.
    pub(crate) who: Option<Identity>,
}

impl Chosen {
    pub fn new(path: PathBuf, is_dir: bool, size: u64, modified: Option<i64>) -> Self {
        Self { path, is_dir, size, modified, who: None }
    }
}

/// What is in a chosen folder goes along with it. Search results can have both.
pub(crate) fn outermost(chosen: &[Chosen]) -> impl Iterator<Item = &Chosen> {
    let folders: HashSet<_> = chosen.iter().filter(|one| one.is_dir).map(|one| one.path.as_path()).collect();
    chosen.iter().filter(move |one| !one.path.ancestors().skip(1).any(|above| folders.contains(above)))
}

/// One thing that is about to go to the trash.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Plan {
    pub path: PathBuf,
    pub(crate) who: Identity,
    /// How many names the file has.
    pub(crate) links: u32,
    /// A second name for the file, in the same folder, until it has safely arrived in the trash. Windows says that a
    /// file went there even when it was too big and is gone for good. Only for files on Windows.
    pub(crate) hold: Option<PathBuf>,
}

/// Something in the trash, and what is needed to bring it back.
#[derive(Clone, Debug)]
pub struct Trashed {
    pub from: PathBuf,
    /// Where it is now.
    pub at: PathBuf,
    /// The system's note about where it came from.
    pub info: PathBuf,
    pub(crate) identity: Identity,
    /// Not known after a crash.
    pub(crate) content: Option<Content>,
    #[cfg(windows)]
    pub(crate) rights: crate::rights::Rights,
}

/// Refuses what isn't the thing that the list showed. Links are only a name, so there is nothing to compare.
pub(crate) fn compare(data: &Metadata, chosen: &Chosen) -> Result<(), Problem> {
    if data.file_type().is_symlink() {
        return Ok(());
    }
    if data.is_dir() != chosen.is_dir {
        return Err(Problem::Replaced);
    }
    let same_date = chosen.modified.is_none() || data.modified().ok().map(seconds) == chosen.modified;
    // The date of a folder changes with what is in it.
    if !data.is_dir() && (data.len() != chosen.size || !same_date) {
        return Err(Problem::Changed);
    }
    Ok(())
}

/// Checks everything that can be checked before anything is changed.
pub fn plan(chosen: &Chosen, hold: &str) -> Result<Plan, Problem> {
    let plan = imp::plan(chosen, hold)?;
    if chosen.who.as_ref().is_some_and(|who| *who != plan.who) {
        return Err(Problem::Replaced);
    }
    Ok(plan)
}

/// Whether there can be a trash for what is at this path. Changes nothing. `true` if that isn't certain, because then
/// the attempt will show it.
pub(crate) fn may_take(path: &Path) -> bool {
    imp::may_take(path)
}

pub fn trash(plan: &Plan) -> Result<Trashed, Problem> {
    imp::trash(plan, &mut |_| Ok(()))
}

/// The same, but writes down where it went before the second name goes, so that it can be found after a crash.
pub(crate) fn trash_and_note(
    plan: &Plan,
    note: &mut dyn FnMut(&Trashed) -> io::Result<()>,
) -> Result<Trashed, Problem> {
    imp::trash(plan, note)
}

/// Without a note about it, there is nothing to rely on after a crash.
fn noted(done: Trashed, note: &mut dyn FnMut(&Trashed) -> io::Result<()>) -> Result<Trashed, Problem> {
    if let Err(error) = note(&done) {
        restore(&done)?;
        return Err(error.into());
    }
    Ok(done)
}

/// Brings it back to where it was, if that place is free. `false` if it is back, but with other permissions.
pub fn restore(done: &Trashed) -> Result<bool, Problem> {
    let place = done.from.parent().ok_or(Problem::NoPlace)?;
    match std::fs::metadata(crate::folder::literal(place)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(Problem::NoPlace),
        _ => {}
    }
    patiently(|| system::rename(&done.at, &done.from, &done.identity, done.content.as_ref())).map_err(|problem| {
        match problem {
            Problem::Gone | Problem::Replaced => Problem::Emptied,
            other => other,
        }
    })?;
    // Without the file, the note means nothing, and the system ignores it.
    let _ = std::fs::remove_file(&done.info);
    #[cfg(windows)]
    return Ok(done.rights.restore(&done.from, done.identity.is_dir).is_ok());
    #[cfg(not(windows))]
    Ok(true)
}

#[cfg(windows)]
pub use imp::tidy;

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::os::windows::fs::MetadataExt;
    use std::rc::Rc;

    use windows::Win32::Foundation::E_ABORT;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation,
        IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName,
        SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };
    use windows_core::{HRESULT, HSTRING, PCWSTR, Ref, Result as ComResult, implement};
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;

    use super::*;
    use crate::folder::literal;
    use crate::rights::Rights;

    pub fn may_take(path: &Path) -> bool {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
        const HARD_LINKS: u32 = 0x40_0000;

        if std::path::absolute(path).is_ok_and(|same| same.as_os_str() != path.as_os_str()) {
            return false;
        }
        let name: Vec<u16> = literal(path).as_os_str().encode_wide().chain([0]).collect();
        let mut drive = vec![0u16; name.len().max(64) + 1];
        let mut abilities = 0;
        // SAFETY: both texts end with a zero, and the lengths are those of the memory.
        let is_known = unsafe {
            GetVolumePathNameW(name.as_ptr(), drive.as_mut_ptr(), drive.len() as u32) != 0
                && GetVolumeInformationW(
                    drive.as_ptr(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut abilities,
                    std::ptr::null_mut(),
                    0,
                ) != 0
        };
        // Files only go to the bin where they can have a second name, see `hold`.
        !is_known || abilities & HARD_LINKS != 0
    }

    pub fn plan(chosen: &Chosen, hold: &str) -> Result<Plan, Problem> {
        let path = &chosen.path;
        // Windows would take such a name for another one.
        if std::path::absolute(path)?.as_os_str() != path.as_os_str() {
            return Err(Problem::NoTrash);
        }
        let folder = path.parent().ok_or(Problem::NoTrash)?;
        let file = system::open(path, FILE_READ_ATTRIBUTES)?;
        let data = file.metadata()?;
        compare(&data, chosen)?;
        if data.file_attributes() & system::NOT_HERE != 0 {
            return Err(Problem::Cloud);
        }
        let who = system::identity(&file, &data);
        if who.id.is_none() {
            // No way to tell afterwards whether it is the same.
            return Err(Problem::NoTrash);
        }
        let hold = data.is_file().then(|| folder.join(hold));
        Ok(Plan { path: path.clone(), who, links: system::links(&file)?, hold })
    }

    pub fn trash(plan: &Plan, note: &mut dyn FnMut(&Trashed) -> io::Result<()>) -> Result<Trashed, Problem> {
        let Plan { path, who, hold, .. } = plan;
        // In the bin it gets others.
        let rights = Rights::of(path)?;
        if let Some(hold) = hold {
            std::fs::hard_link(literal(path), literal(hold)).map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => Problem::Gone,
                // Without the second name it would be a matter of luck.
                _ => Problem::NoTrash,
            })?;
            if system::identify(hold)? != *who {
                // Just made, and of another file that took the place.
                let _ = system::remove_name(hold, &system::identify(hold)?);
                return Err(Problem::Replaced);
            }
        } else if system::identify(path)? != *who {
            return Err(Problem::Replaced);
        }
        let result = recycle(path).and_then(|at| match at {
            Some(at) => arrived(path, at, who, rights),
            None if hold.is_some() => Err(Problem::NoTrash),
            None => Err(Problem::Destroyed),
        });
        let result = result.and_then(|done| noted(done, note));
        if let Some(hold) = hold {
            if result.is_err() && std::fs::symlink_metadata(literal(path)).is_err() {
                // Gone, but not in the trash. This is what the second name is for.
                std::fs::hard_link(literal(hold), literal(path))?;
            }
            // If this fails, it stays in the list of unfinished things.
            let _ = patiently(|| system::remove_name(hold, who));
        }
        result
    }

    fn arrived(from: &Path, at: PathBuf, who: &Identity, rights: Rights) -> Result<Trashed, Problem> {
        let file = system::open(&at, FILE_READ_ATTRIBUTES)?;
        let data = file.metadata()?;
        let identity = system::identity(&file, &data);
        drop(file);
        // Next to the file `$R…` with the content, Windows keeps `$I…` with the old path.
        let name = at.file_name().unwrap_or_default().to_string_lossy();
        let info = at.with_file_name(name.replacen("$R", "$I", 1));
        let done = Trashed { from: from.into(), content: Some(content(&data)), info, at, identity, rights };
        if done.identity != *who {
            // Another file took the place at the last moment. It goes back.
            restore(&done)?;
            return Err(Problem::Replaced);
        }
        Ok(done)
    }

    /// What is left of an earlier try that was cut off. If the second name is the only one left, the file gets its old
    /// name back.
    pub fn tidy(plan: &Plan) -> Result<(), Problem> {
        let Some(hold) = &plan.hold else { return Ok(()) };
        let links = match system::open(hold, FILE_READ_ATTRIBUTES) {
            Ok(file) if system::identity(&file, &file.metadata()?) == plan.who => system::links(&file)?,
            Ok(_) => return Err(Problem::Replaced),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        // With the second name there was one more than before. If not, the first is neither in its place nor in the trash.
        if links <= plan.links {
            std::fs::hard_link(literal(hold), literal(&plan.path))?;
        }
        patiently(|| system::remove_name(hold, &plan.who))
    }

    #[derive(Default)]
    struct Log {
        /// Windows was about to delete it for good.
        refused: bool,
        at: Option<PathBuf>,
    }

    /// Hears about each step, and can stop it.
    #[implement(IFileOperationProgressSink)]
    struct Sink(Rc<RefCell<Log>>);

    #[allow(non_snake_case)]
    impl IFileOperationProgressSink_Impl for Sink_Impl {
        fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> ComResult<()> {
            if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
                self.0.borrow_mut().refused = true;
                return Err(E_ABORT.into());
            }
            Ok(())
        }

        fn PostDeleteItem(&self, _: u32, _: Ref<IShellItem>, _: HRESULT, new: Ref<IShellItem>) -> ComResult<()> {
            if let Some(new) = new.as_ref() {
                // SAFETY: the text belongs to us and ends with a zero. It is read before it is freed.
                let path = unsafe {
                    let text = new.GetDisplayName(SIGDN_FILESYSPATH)?;
                    let path = PathBuf::from(HSTRING::from_wide(text.as_wide()).to_os_string());
                    CoTaskMemFree(Some(text.0.cast()));
                    path
                };
                self.0.borrow_mut().at = Some(path);
            }
            Ok(())
        }

        fn StartOperations(&self) -> ComResult<()> {
            Ok(())
        }
        fn FinishOperations(&self, _: HRESULT) -> ComResult<()> {
            Ok(())
        }
        fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> ComResult<()> {
            Ok(())
        }
        fn PostRenameItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> ComResult<()> {
            Ok(())
        }
        fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> ComResult<()> {
            Ok(())
        }
        fn PostMoveItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> ComResult<()> {
            Ok(())
        }
        fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> ComResult<()> {
            Ok(())
        }
        fn PostCopyItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> ComResult<()> {
            Ok(())
        }
        fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> ComResult<()> {
            Ok(())
        }
        fn PostNewItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: &PCWSTR,
            _: u32,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> ComResult<()> {
            Ok(())
        }
        fn UpdateProgress(&self, _: u32, _: u32) -> ComResult<()> {
            Ok(())
        }
        fn ResetTimer(&self) -> ComResult<()> {
            Ok(())
        }
        fn PauseTimer(&self) -> ComResult<()> {
            Ok(())
        }
        fn ResumeTimer(&self) -> ComResult<()> {
            Ok(())
        }
    }

    /// Where Windows put it. Nothing if it says that it worked, but doesn't say where.
    fn recycle(path: &Path) -> Result<Option<PathBuf>, Problem> {
        let log = Rc::new(RefCell::new(Log::default()));
        // SAFETY: COM is open on this thread while it is used, and only closed if it was opened. All objects are
        // dropped before that.
        let result = unsafe {
            let ready = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
            let result = perform(path, &log);
            if ready {
                CoUninitialize();
            }
            result
        };
        let Log { refused, at } = log.take();
        match result {
            _ if refused => Err(Problem::NoTrash),
            Ok(()) => Ok(at),
            Err(error) => Err(problem(error.code())),
        }
    }

    /// # Safety
    /// COM has to be open on this thread.
    unsafe fn perform(path: &Path, log: &Rc<RefCell<Log>>) -> ComResult<()> {
        unsafe {
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            // Without "connected elements", or a web page would take the folder with its pictures along.
            let flags = FOFX_RECYCLEONDELETE | FOF_NO_UI | FOFX_EARLYFAILURE | FOF_NO_CONNECTED_ELEMENTS;
            operation.SetOperationFlags(flags)?;
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
            let sink: IFileOperationProgressSink = Sink(log.clone()).into();
            operation.DeleteItem(&item, &sink)?;
            operation.PerformOperations()
        }
    }

    /// Windows' copy engine has errors of its own.
    fn problem(code: HRESULT) -> Problem {
        match code.0 as u32 {
            0x8027_0027 | 0x8027_0028 | 0x8007_0020 => Problem::InUse,
            0x8027_0002 | 0x8027_0021 | 0x8027_003F | 0x8007_0005 => Problem::NotAllowed,
            0x8027_0023 | 0x8007_0002 | 0x8007_0003 => Problem::Gone,
            0x8027_0035..=0x8027_003B => Problem::NoTrash,
            _ => Problem::Other(io::Error::from_raw_os_error(code.0)),
        }
    }
}

/// Follows <https://specifications.freedesktop.org/trash/1.0/>.
#[cfg(not(windows))]
mod imp {
    use std::ffi::OsString;
    use std::fs::{self, DirBuilder, File, symlink_metadata};
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    use super::*;

    /// As `places`, but without making them.
    pub fn may_take(path: &Path) -> bool {
        let Ok(device) = symlink_metadata(path).map(|data| data.dev()) else { return true };
        let user = rustix::process::getuid().as_raw();
        let is_here = |folder: &Path| folder.ancestors().find_map(|at| fs::metadata(at).ok()).map(|at| at.dev());
        if home().is_some_and(|home| is_here(&home) == Some(device)) {
            return true;
        }
        let Some(top) = top(path, device) else { return false };
        shared(&top).is_some() || {
            let own = top.join(format!(".Trash-{user}"));
            match symlink_metadata(&own) {
                Ok(own) => own.is_dir() && own.uid() == user,
                Err(_) => rustix::fs::access(&top, rustix::fs::Access::WRITE_OK).is_ok(),
            }
        }
    }

    pub fn plan(chosen: &Chosen, _: &str) -> Result<Plan, Problem> {
        let data = symlink_metadata(&chosen.path)?;
        compare(&data, chosen)?;
        Ok(Plan { path: chosen.path.clone(), who: system::identity(&data), links: data.nlink() as u32, hold: None })
    }

    pub fn trash(plan: &Plan, note: &mut dyn FnMut(&Trashed) -> io::Result<()>) -> Result<Trashed, Problem> {
        let path = &plan.path;
        let device = symlink_metadata(path)?.dev();
        let user = rustix::process::getuid().as_raw();
        let mut last = Problem::NoTrash;
        for (bin, top) in places(path, device, user) {
            match move_into(&bin, top.as_deref(), plan) {
                // Another place may work.
                Err(problem @ (Problem::Other(_) | Problem::NotAllowed | Problem::Unsafe)) => last = problem,
                result => return result.and_then(|done| noted(done, note)),
            }
        }
        Err(match last {
            // Such as a rename to what turned out to be another drive.
            Problem::Other(_) => Problem::NoTrash,
            other => other,
        })
    }

    fn home() -> Option<PathBuf> {
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|data| data.is_absolute());
        let data = data.or_else(|| Some(std::env::home_dir()?.join(".local/share")));
        Some(data?.join("Trash"))
    }

    /// The top of the drive that it is on.
    fn top(path: &Path, device: u64) -> Option<PathBuf> {
        let above = path.ancestors().skip(1);
        above
            .take_while(|folder| symlink_metadata(folder).is_ok_and(|at| at.dev() == device))
            .last()
            .map(Path::to_owned)
    }

    /// The administrator made it for everyone. Only safe if nobody can touch what belongs to others.
    fn shared(top: &Path) -> Option<PathBuf> {
        const STICKY: u32 = 0o1000;
        let shared = top.join(".Trash");
        symlink_metadata(&shared).is_ok_and(|at| at.is_dir() && at.mode() & STICKY != 0).then_some(shared)
    }

    /// The usable trash folders for this drive, with the folder that paths are relative to.
    fn places(path: &Path, device: u64, user: u32) -> Vec<(PathBuf, Option<PathBuf>)> {
        let private = |folder: &Path| DirBuilder::new().recursive(true).mode(0o700).create(folder).is_ok();
        if let Some(home) = home()
            && private(&home)
            && fs::metadata(&home).is_ok_and(|home| home.dev() == device)
        {
            return vec![(home, None)];
        }
        let Some(top) = top(path, device) else { return Vec::new() };
        let mut places = Vec::new();
        if let Some(shared) = shared(&top) {
            places.push(shared.join(user.to_string()));
        }
        places.push(top.join(format!(".Trash-{user}")));
        places
            .retain(|bin| private(bin) && symlink_metadata(bin).is_ok_and(|data| data.is_dir() && data.uid() == user));
        places.into_iter().map(|bin| (bin, Some(top.to_owned()))).collect()
    }

    fn move_into(bin: &Path, top: Option<&Path>, plan: &Plan) -> Result<Trashed, Problem> {
        for folder in ["files", "info"] {
            DirBuilder::new().recursive(true).mode(0o700).create(bin.join(folder))?;
        }
        let path = &plan.path;
        let noted = top.and_then(|top| path.strip_prefix(top).ok()).unwrap_or(path);
        let now = seconds(std::time::SystemTime::now());
        let text = format!("[Trash Info]\nPath={}\nDeletionDate={}\n", escape(noted), date(now));
        let name = path.file_name().ok_or(Problem::NoTrash)?;
        for try_number in 1..10_000 {
            let mut new = OsString::from(name);
            if try_number > 1 {
                new.push(format!(".{try_number}"));
            }
            let at = bin.join("files").join(&new);
            new.push(".trashinfo");
            let info = bin.join("info").join(new);
            // The note comes first, and reserves the name.
            let mut file = match File::create_new(&info) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                file => file?,
            };
            let moved = file.write_all(text.as_bytes()).map_err(Problem::from);
            match moved.and_then(|()| system::rename(path, &at, &plan.who, None)) {
                Ok((identity, data)) => {
                    return Ok(Trashed { from: path.clone(), at, info, identity, content: Some(content(&data)) });
                }
                Err(problem) => {
                    let _ = fs::remove_file(&info);
                    if !matches!(problem, Problem::Taken) {
                        return Err(problem);
                    }
                }
            }
        }
        Err(Problem::Taken)
    }

    /// As in web addresses.
    fn escape(path: &Path) -> String {
        let mut text = String::new();
        for byte in path.as_os_str().as_bytes() {
            match byte {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => text.push(*byte as char),
                _ => text.push_str(&format!("%{byte:02X}")),
            }
        }
        text
    }

    /// Like `2026-12-25T18:34:00`.
    fn date(now: i64) -> String {
        format!("{}:{:02}", crate::text::date(crate::process::local_time(now)).replace(' ', "T"), now.rem_euclid(60))
    }
}

/// A name for the second name that nobody else uses.
pub fn hold_name(number: usize) -> String {
    random_name(number, "hold")
}

pub(crate) fn random_name(number: usize, ending: &str) -> String {
    use std::hash::{BuildHasher, RandomState};
    // Different for each call, and hard to guess.
    let random = RandomState::new().hash_one((std::process::id(), number));
    format!(".ggb-{random:016x}.{ending}")
}
