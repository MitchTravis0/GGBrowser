//! Who is asking, and whether a folder's permissions let them list it.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Wdk::System::SystemServices::RtlValidRelativeSecurityDescriptor;
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, FILE_ALL_ACCESS, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0,
    FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdType, OPEN_EXISTING, OpenFileById,
    READ_CONTROL, SYNCHRONIZE,
};
use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken, SetThreadToken,
};

use crate::client::RunBy;

/// Stands for this process's own identity, and needs neither opening nor closing. Works even while a
/// thread acts as someone who may not open it. `GetCurrentProcessToken` in the Windows headers.
const PROCESS_TOKEN: HANDLE = -4isize as HANDLE;

const PARTS: OBJECT_SECURITY_INFORMATION =
    OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;

pub(crate) fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

pub(crate) fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// A folder's permissions, in Windows' own self-contained form. Many folders share the same bytes.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Rule(Vec<u8>);

impl Rule {
    /// Reads the permissions, but nothing in the folder.
    pub fn of(path: &Path) -> io::Result<Self> {
        let path = wide(path.as_os_str());
        // These flags open folders, open links themselves, and use the right from `read_any_rule`.
        let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        // SAFETY: the path ends in zero, and the handle is owned by `folder` once it is known to be valid.
        let folder = unsafe {
            let handle = CreateFileW(path.as_ptr(), READ_CONTROL, share, null(), OPEN_EXISTING, flags, null_mut());
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(handle)
        };
        Self::of_open(&folder)
    }

    /// Reads the permissions of the folder with this NTFS file number. This can't end up at another
    /// folder that took over the path. `drive` is any open file or folder on the drive.
    pub fn of_number(drive: &File, number: u64) -> io::Result<Self> {
        let id = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: number as i64 },
        };
        let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        // SAFETY: `id` is live for the call, and the handle is owned once it is known to be valid.
        let folder = unsafe {
            let handle = OpenFileById(drive.as_raw_handle(), &id, READ_CONTROL, share, null(), flags);
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(handle)
        };
        Self::of_open(&folder)
    }

    fn of_open(folder: &OwnedHandle) -> io::Result<Self> {
        Self::parts_of(folder.as_raw_handle(), PARTS)
    }

    /// Only says who owns an open file or pipe.
    pub(crate) fn owner_of(file: &File) -> io::Result<Self> {
        Self::parts_of(file.as_raw_handle(), OWNER_SECURITY_INFORMATION)
    }

    fn parts_of(handle: RawHandle, parts: OBJECT_SECURITY_INFORMATION) -> io::Result<Self> {
        let mut needed = 0;
        // SAFETY: a null buffer of size zero only asks for the size.
        unsafe { GetKernelObjectSecurity(handle, parts, null_mut(), 0, &mut needed) };
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut bytes = vec![0u8; needed as usize];
        // SAFETY: the buffer has the size that is passed.
        check(unsafe { GetKernelObjectSecurity(handle, parts, bytes.as_mut_ptr().cast(), needed, &mut needed) })?;
        Ok(Self(bytes))
    }

    pub fn size(&self) -> usize {
        self.0.len()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn from_bytes(bytes: Vec<u8>) -> io::Result<Self> {
        // SAFETY: Windows checks the bytes without reading past the length given.
        let valid = unsafe {
            RtlValidRelativeSecurityDescriptor(
                bytes.as_ptr() as *mut _,
                bytes.len() as u32,
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION,
            )
        };
        if valid { Ok(Self(bytes)) } else { Err(io::ErrorKind::InvalidData.into()) }
    }

    /// From Windows' text form, such as `O:BAG:BAD:P(A;;FA;;;WD)`.
    pub fn parse(text: &str) -> io::Result<Self> {
        let text = wide(OsStr::new(text));
        let (mut rule, mut size) = (null_mut(), 0);
        // SAFETY: on success, `rule` points to `size` bytes that must be freed with `LocalFree`.
        unsafe {
            check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut rule,
                &mut size,
            ))?;
            let bytes = std::slice::from_raw_parts(rule.cast::<u8>(), size as usize).to_vec();
            LocalFree(rule);
            Ok(Self(bytes))
        }
    }

    /// The access list in Windows' text form.
    fn access_text(&self) -> io::Result<String> {
        let (mut text, mut length) = (null_mut(), 0);
        // SAFETY: the bytes are a complete descriptor. On success, `text` points to `length` characters that
        // must be freed with `LocalFree`.
        unsafe {
            check(ConvertSecurityDescriptorToStringSecurityDescriptorW(
                self.0.as_ptr() as *mut _,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                &mut length,
            ))?;
            let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, length as usize));
            LocalFree(text.cast());
            Ok(result.trim_end_matches('\0').to_owned())
        }
    }

    /// Whether the owner is one who may run the service.
    pub(crate) fn is_owned_by(&self, run_by: RunBy) -> io::Result<bool> {
        for account in ["SY", "BA"] {
            let account = Sid::parse(account)?;
            // SAFETY: `account` is live for the call.
            if unsafe { self.has_owner(account.0) }? {
                return Ok(true);
            }
        }
        Ok(run_by == RunBy::AlsoThisAccount && self.is_owned_by_this_process(TokenUser)?)
    }

    /// # Safety
    /// `account` must point to a valid account.
    unsafe fn has_owner(&self, account: PSID) -> io::Result<bool> {
        let (mut owner, mut defaulted) = (null_mut(), 0);
        // SAFETY: the bytes are a complete descriptor, and the owner in it is checked before use.
        unsafe {
            check(GetSecurityDescriptorOwner(self.0.as_ptr() as *mut _, &mut owner, &mut defaulted))?;
            Ok(!owner.is_null() && EqualSid(owner, account) != 0)
        }
    }

    /// Whether the owner is this account (`TokenUser`), or the one that new files of this process get
    /// (`TokenOwner`), which can be the administrators as a group.
    fn is_owned_by_this_process(&self, kind: TOKEN_INFORMATION_CLASS) -> io::Result<bool> {
        assert!(kind == TokenUser || kind == TokenOwner);
        // Room for the struct and the account after it, aligned for the pointer inside.
        let mut buffer = [0u64; 32];
        let mut needed = 0;
        // SAFETY: the size is that of a live buffer. Once filled, both kinds start with a pointer to
        // an account, which is also in the buffer.
        unsafe {
            check(GetTokenInformation(
                PROCESS_TOKEN,
                kind,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                &mut needed,
            ))?;
            self.has_owner(*buffer.as_ptr().cast::<PSID>())
        }
    }

    /// For creating something with these permissions. Must not outlive `self`.
    pub(crate) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.as_ptr() as *mut _,
            bInheritHandle: 0,
        }
    }

    /// Replaces the access list of a folder, and its label if `label` is set.
    pub fn apply(&self, path: &Path, label: bool) -> io::Result<()> {
        let path = wide(path.as_os_str());
        let parts = DACL_SECURITY_INFORMATION
            | PROTECTED_DACL_SECURITY_INFORMATION
            | if label { LABEL_SECURITY_INFORMATION } else { 0 };
        // SAFETY: the bytes are a complete descriptor made by Windows.
        check(unsafe { SetFileSecurityW(path.as_ptr(), parts, self.0.as_ptr() as *mut _) })
    }
}

/// Lets this process read the permissions of folders that are closed to it. Only works for
/// administrators; returns whether it did.
pub fn read_any_rule() -> io::Result<bool> {
    use_right(SE_BACKUP_NAME, true)
}

/// Takes it back, together with the right to write everywhere, which also allows part of what reading needs. Some
/// programs start others with both already on.
pub fn read_only_open_rules() -> io::Result<()> {
    use_right(SE_BACKUP_NAME, false)?;
    use_right(SE_RESTORE_NAME, false).map(|_| ())
}

/// Does `work` with the right to change how a whole drive is kept.
pub(crate) fn managing_drives<T>(work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    // Without it, `work` says what is missing.
    use_right(SE_MANAGE_VOLUME_NAME, true)?;
    let result = work();
    use_right(SE_MANAGE_VOLUME_NAME, false)?;
    result
}

/// Turns a right on or off. Returns whether this process has it at all.
fn use_right(name: windows_sys::core::PCWSTR, on: bool) -> io::Result<bool> {
    let mut handle = null_mut();
    // SAFETY: the pointers are to live locals, and the handle is owned once.
    unsafe {
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut handle))?;
        let process = OwnedHandle::from_raw_handle(handle);
        let mut wanted = TOKEN_PRIVILEGES { PrivilegeCount: 1, ..Default::default() };
        wanted.Privileges[0].Attributes = if on { SE_PRIVILEGE_ENABLED } else { 0 };
        check(LookupPrivilegeValueW(null(), name, &mut wanted.Privileges[0].Luid))?;
        check(AdjustTokenPrivileges(process.as_raw_handle(), 0, &wanted, 0, null_mut(), null_mut()))?;
        // It reports success even when it did nothing.
        Ok(GetLastError() != ERROR_NOT_ALL_ASSIGNED)
    }
}

/// An account or group.
pub struct Sid(PSID);

impl Sid {
    /// From text such as `S-1-5-32-545`, or a two-letter short form such as `BU`.
    pub fn parse(text: &str) -> io::Result<Self> {
        let mut sid = null_mut();
        // SAFETY: on success, `sid` must be freed with `LocalFree`, which `drop` does.
        check(unsafe { ConvertStringSidToSidW(wide(OsStr::new(text)).as_ptr(), &mut sid) })?;
        Ok(Self(sid))
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: this came from `ConvertStringSidToSidW` and is freed once.
        unsafe { LocalFree(self.0) };
    }
}

/// Gives this thread its own identity back when dropped.
struct Revert;

impl Drop for Revert {
    fn drop(&mut self) {
        // SAFETY: null means this thread, and no token means its own identity again.
        if unsafe { SetThreadToken(null(), null_mut()) } == 0 {
            // Going on would mean working as someone else.
            std::process::abort();
        }
    }
}

/// Who is asking: an account together with its groups and limits.
pub struct User(OwnedHandle);

impl User {
    pub fn current() -> io::Result<Self> {
        Self::limited(&[], &[], false)
    }

    /// The current user, with the groups in `without` taken away. If `only` isn't empty, access is
    /// also refused unless those groups would have it. `low` gives the trust level of a sandbox.
    pub fn limited(without: &[&Sid], only: &[&Sid], low: bool) -> io::Result<Self> {
        let list = |sids: &[&Sid]| -> Vec<SID_AND_ATTRIBUTES> {
            sids.iter().map(|sid| SID_AND_ATTRIBUTES { Sid: sid.0, Attributes: 0 }).collect()
        };
        let (without, only) = (list(without), list(only));
        let mut handle = null_mut();
        // SAFETY: the pointers and counts describe live arrays, and each handle is owned once.
        unsafe {
            check(OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY, &mut handle))?;
            let process = OwnedHandle::from_raw_handle(handle);
            check(CreateRestrictedToken(
                process.as_raw_handle(),
                0,
                without.len() as u32,
                without.as_ptr(),
                0,
                null(),
                only.len() as u32,
                only.as_ptr(),
                &mut handle,
            ))?;
            let limited = OwnedHandle::from_raw_handle(handle);
            // Access checks and threads need an impersonation token.
            let rights = TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_DUPLICATE | TOKEN_ADJUST_DEFAULT;
            check(DuplicateTokenEx(
                limited.as_raw_handle(),
                rights,
                null(),
                SecurityImpersonation,
                TokenImpersonation,
                &mut handle,
            ))?;
            let user = Self(OwnedHandle::from_raw_handle(handle));
            if low {
                let sid = Sid::parse("S-1-16-4096")?;
                // The group is marked as a trust level, 0x20.
                let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid.0, Attributes: 0x20 } };
                let size = size_of_val(&label) as u32 + GetLengthSid(sid.0);
                check(SetTokenInformation(
                    user.0.as_raw_handle(),
                    TokenIntegrityLevel,
                    (&raw const label).cast(),
                    size,
                ))?;
            }
            Ok(user)
        }
    }

    /// Whoever opened the other end of a pipe. Something must have been read from it first.
    pub(crate) fn of_client(pipe: &File) -> io::Result<Self> {
        let mut handle = null_mut();
        // SAFETY: the pipe is open, and the token is owned once.
        unsafe {
            check(ImpersonateNamedPipeClient(pipe.as_raw_handle()))?;
            let _revert = Revert;
            // The 1 opens it with the service's own rights, since the client may lack them.
            check(OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut handle))?;
            Ok(Self(OwnedHandle::from_raw_handle(handle)))
        }
    }

    /// Asks Windows, without touching the drive.
    pub fn can_list(&self, rule: &Rule) -> io::Result<bool> {
        let kinds = GENERIC_MAPPING {
            GenericRead: FILE_GENERIC_READ,
            GenericWrite: FILE_GENERIC_WRITE,
            GenericExecute: FILE_GENERIC_EXECUTE,
            GenericAll: FILE_ALL_ACCESS,
        };
        let mut privileges = PRIVILEGE_SET::default();
        let mut size = size_of::<PRIVILEGE_SET>() as u32;
        let (mut granted, mut allowed) = (0, 0);
        // SAFETY: the rule is a complete descriptor made by Windows, and the rest are live locals.
        check(unsafe {
            AccessCheck(
                rule.0.as_ptr() as *mut _,
                self.0.as_raw_handle(),
                FILE_LIST_DIRECTORY | SYNCHRONIZE,
                &kinds,
                &mut privileges,
                &mut size,
                &mut granted,
                &mut allowed,
            )
        })?;
        Ok(allowed != 0)
    }

    /// Runs `work` with this thread acting as this user.
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> io::Result<T> {
        // SAFETY: null means this thread, and the token outlives the call.
        check(unsafe { SetThreadToken(null(), self.0.as_raw_handle()) })?;
        let _revert = Revert;
        Ok(work())
    }
}

/// Everything for the system, administrators, and whoever made it. Nothing for others.
const PRIVATE: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)";

/// Makes a folder that other users can't open, or checks one that exists.
///
/// Someone else could have made the folder first to read what is put in it, so anything but exactly the
/// right owner and permissions is refused.
pub fn private_folder(path: &Path) -> io::Result<()> {
    let wanted = Rule::parse(PRIVATE)?;
    let wide_path = wide(path.as_os_str());
    // SAFETY: the path ends in zero, and the attributes point into `wanted`, which is still alive.
    let made = check(unsafe { CreateDirectoryW(wide_path.as_ptr(), &wanted.attributes()) });
    if let Err(error) = made
        && error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32)
    {
        return Err(error);
    }
    let refuse = |why| Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
    let data = std::fs::symlink_metadata(path)?;
    if !data.is_dir() || data.file_type().is_symlink() {
        return refuse("the data folder is something else");
    }
    let found = Rule::of(path)?;
    // Windows may add flags of its own before the first entry.
    let entries = |rule: &Rule| -> io::Result<String> {
        let text = rule.access_text()?;
        let (flags, entries) = text.split_once('(').unwrap_or((&text, ""));
        Ok(if flags.contains('P') { entries.to_owned() } else { String::new() })
    };
    if entries(&found)? != entries(&wanted)? {
        return refuse("other users may be able to open the data folder");
    }
    if !found.is_owned_by_this_process(TokenOwner)? {
        return refuse("the data folder belongs to someone else");
    }
    Ok(())
}

/// Whether this folder is one that `private_folder` made for Windows or an administrator, so that nobody
/// else can have put anything in it.
pub fn is_private_folder(path: &Path) -> io::Result<bool> {
    let data = std::fs::symlink_metadata(path)?;
    Ok(data.is_dir() && !data.file_type().is_symlink() && Rule::of(path)?.is_owned_by(RunBy::Administrator)?)
}
