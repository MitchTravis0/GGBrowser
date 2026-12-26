//! The one unsafe call this crate needs.
#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;

use windows_sys::Win32::System::IO::DeviceIoControl;

/// Sends a request to a drive. Returns how many bytes of `output` were filled.
pub(crate) fn ask(volume: &File, request: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    // SAFETY: both buffers are valid for the lengths given, the handle stays open for the whole
    // call, and it was not opened for overlapped use, so the call has finished when it returns.
    let ok = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            request,
            input.as_ptr().cast(),
            input.len() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut filled,
            null_mut(),
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(filled as usize) }
}
