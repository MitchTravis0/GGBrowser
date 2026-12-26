//! Who may use a file. Windows changes that when it moves something to the Recycle Bin.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Wdk::System::SystemServices::RtlValidRelativeSecurityDescriptor;
use windows_sys::Win32::Security::Authorization::{SE_FILE_OBJECT, SetNamedSecurityInfoW};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED, SetKernelObjectSecurity,
    UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{READ_CONTROL, WRITE_DAC};

use crate::actions::system::open;
use crate::folder::literal;

/// The list of permissions, the way Windows stores it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Rights(Vec<u32>);

/// The first number has the flags in its upper half.
const CONTROL: usize = 0;

impl Rights {
    pub fn of(path: &Path) -> io::Result<Self> {
        let file = open(path, READ_CONTROL)?;
        let mut needed = 0;
        // In numbers of 4 bytes, because the header has to be aligned.
        let mut data = vec![0u32; 64];
        loop {
            let size = (data.len() * 4) as u32;
            // SAFETY: the file is open, and Windows writes no more than the size that is passed.
            let done = unsafe {
                let to = data.as_mut_ptr().cast();
                GetKernelObjectSecurity(file.as_raw_handle(), DACL_SECURITY_INFORMATION, to, size, &mut needed)
            };
            if done != 0 {
                data.truncate((needed as usize).div_ceil(4).max(5));
                return Ok(Self(data));
            }
            if needed <= size {
                return Err(io::Error::last_os_error());
            }
            data.resize((needed as usize).div_ceil(4), 0);
        }
    }

    pub(crate) fn numbers(&self) -> &[u32] {
        &self.0
    }

    /// Only from what `numbers` gave before.
    pub(crate) fn from_numbers(numbers: Vec<u32>) -> Option<Self> {
        // SAFETY: the data is long enough for the header, and Windows only reads as much as is passed.
        let is_valid = numbers.len() >= 5
            && unsafe {
                RtlValidRelativeSecurityDescriptor(numbers.as_ptr().cast_mut().cast(), (numbers.len() * 4) as u32, 0)
            };
        is_valid.then_some(Self(numbers))
    }

    fn flags(&self) -> u16 {
        (self.0[CONTROL] >> 16) as u16
    }

    /// Whether it takes nothing over from the folder above.
    fn is_protected(&self) -> bool {
        self.flags() & SE_DACL_PROTECTED != 0
    }

    /// Gives something these rights again. What is in a folder takes over from it again what it should.
    pub fn restore(&self, path: &Path, is_folder: bool) -> io::Result<()> {
        if is_folder && !self.is_protected() {
            self.pass_down(path)?;
        }
        let mut data = self.0.clone();
        if self.flags() & SE_DACL_AUTO_INHERITED != 0 {
            // Or Windows would forget that they come from above.
            data[CONTROL] |= u32::from(SE_DACL_AUTO_INHERIT_REQ) << 16;
        }
        let protection = if self.is_protected() {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        let file = open(path, WRITE_DAC)?;
        // SAFETY: the file is open, and the data is what Windows gave us, plus one flag.
        let done = unsafe {
            let what = DACL_SECURITY_INFORMATION | protection;
            SetKernelObjectSecurity(file.as_raw_handle(), what, data.as_mut_ptr().cast())
        };
        if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    fn pass_down(&self, folder: &Path) -> io::Result<()> {
        let mut data = self.0.clone();
        let (mut present, mut list, mut default) = (0, null_mut(), 0);
        let name: Vec<u16> = literal(folder).as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the data is what Windows gave us and lives until the end, as does the name, which ends with a zero.
        let error = unsafe {
            if GetSecurityDescriptorDacl(data.as_mut_ptr().cast(), &mut present, &mut list, &mut default) == 0 {
                return Err(io::Error::last_os_error());
            }
            if present == 0 || list.is_null() {
                return Ok(());
            }
            let what = DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION;
            SetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, what, null_mut(), null_mut(), list, null())
        };
        if error == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(error as i32)) }
    }
}
