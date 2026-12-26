//! Runs the service the way Windows wants it: started at boot, without anyone signed in.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use ggb_platform::{Scan, make_journal, scan_table};
use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows_sys::Win32::System::Services::*;

use crate::access::{check, managing_drives, private_folder, wide};
use crate::setup::{self, NAME};
use crate::{Service, Settings};

/// The pipe that the app asks.
pub const PIPE: &str = r"\\.\pipe\ggbrowser";

const FIXED: u32 = 3;
/// A longer log than this is replaced at the next start.
const LONG: u64 = 1 << 20;

/// Why the service gave up. Windows keeps the number for whoever asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Someone else may have made the folder for the lists.
    Data = 1,
    /// Another program answers under the service's name.
    Taken = 2,
    Other = 3,
}

type Drives = Vec<(String, Box<dyn Fn() -> Scan + Send>)>;

/// The built-in drives that have a table of files to read.
pub fn drives() -> Vec<String> {
    // SAFETY: takes nothing and returns a number.
    let present = unsafe { GetLogicalDrives() };
    let is_ntfs = |name: &String| {
        let root = wide(format!(r"{name}\").as_ref());
        let mut system = [0u16; 32];
        // SAFETY: the path ends in zero, the size is that of the buffer, and the rest may be null.
        unsafe {
            GetDriveTypeW(root.as_ptr()) == FIXED
                && GetVolumeInformationW(
                    root.as_ptr(),
                    null_mut(),
                    0,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    system.as_mut_ptr(),
                    system.len() as u32,
                ) != 0
                && system.starts_with(&"NTFS\0".encode_utf16().collect::<Vec<_>>())
        }
    };
    (0..26u8)
        .filter(|at| present >> at & 1 != 0)
        .map(|at| format!("{}:", char::from(b'A' + at)))
        .filter(is_ntfs)
        .collect()
}

/// The log never holds file names. Only administrators can read it.
fn open_log(data: &Path) -> io::Result<File> {
    let path = data.join("service.log");
    if fs::metadata(&path).is_ok_and(|log| log.len() > LONG) {
        fs::rename(&path, data.join("service.old.log"))?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

/// Runs until `stop` says so. `stopping` is called before the lists are saved.
fn serve(
    pipe: &str,
    data: PathBuf,
    drives: Drives,
    stop: &Receiver<()>,
    started: impl FnOnce(),
    stopping: impl FnOnce(),
) -> Result<(), Fault> {
    private_folder(&data).map_err(|_| Fault::Data)?;
    let file = Mutex::new(open_log(&data).map_err(|_| Fault::Data)?);
    let log = move |line: &str| {
        let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |time| time.as_secs());
        if let Ok(mut file) = file.lock() {
            let _ = writeln!(file, "{time} {line}");
        }
    };
    log("starting");
    let make_journal = |drive: &Path| managing_drives(|| make_journal(drive));
    let settings = Settings { pipe: pipe.into(), data, drives, make_journal: Some(make_journal), log: Box::new(log) };
    let service = Service::start(settings).map_err(|error| match error.kind() {
        io::ErrorKind::PermissionDenied => Fault::Taken,
        _ => Fault::Other,
    })?;
    started();
    while let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(Duration::from_secs(1)) {
        if service.is_broken() {
            return Err(Fault::Other);
        }
    }
    stopping();
    // Saves the lists, which can take seconds.
    drop(service);
    Ok(())
}

static STOP: OnceLock<Mutex<Sender<()>>> = OnceLock::new();

/// Only for Windows: fails when started by a person.
pub fn run() -> io::Result<()> {
    let mut name = wide(NAME.as_ref());
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: the table ends with an empty entry, and both live until the call returns, which is after the end.
    check(unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) })
}

unsafe extern "system" fn on_control(
    control: u32,
    _: u32,
    _: *mut core::ffi::c_void,
    _: *mut core::ffi::c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            if let Some(stop) = STOP.get()
                && let Ok(stop) = stop.lock()
            {
                let _ = stop.send(());
            }
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

unsafe extern "system" fn main(_: u32, _: *mut windows_sys::core::PWSTR) {
    let (sender, stop) = channel();
    let _ = STOP.set(sender.into());
    let name = wide(NAME.as_ref());
    // SAFETY: the name ends in zero, and the handler uses only a static.
    let handle = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(on_control), std::ptr::null()) };
    if handle.is_null() {
        return;
    }
    let tell = |state, wait: Duration, fault: Option<Fault>| {
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: if state == SERVICE_RUNNING {
                SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
            } else {
                0
            },
            dwWin32ExitCode: if fault.is_some() { ERROR_SERVICE_SPECIFIC_ERROR } else { NO_ERROR },
            dwServiceSpecificExitCode: fault.map_or(0, |fault| fault as u32),
            dwCheckPoint: 0,
            dwWaitHint: wait.as_millis() as u32,
        };
        // SAFETY: the handle is valid as long as the process runs.
        unsafe { SetServiceStatus(handle, &status) };
    };
    tell(SERVICE_START_PENDING, Duration::from_secs(10), None);
    let result = setup::Place::real().map_err(|_| Fault::Other).and_then(|place| {
        let drives: Drives =
            drives().into_iter().map(|name| (name, Box::new(scan_table) as Box<dyn Fn() -> Scan + Send>)).collect();
        let started = || tell(SERVICE_RUNNING, Duration::ZERO, None);
        serve(PIPE, place.data, drives, &stop, started, || tell(SERVICE_STOP_PENDING, setup::PATIENCE, None))
    });
    // The process ends once Windows knows this.
    tell(SERVICE_STOPPED, Duration::ZERO, result.err());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{Client, RunBy};
    use crate::protocol::{Reply, Request};

    #[test]
    fn starts_answers_and_stops() {
        let data = std::env::temp_dir().join(format!("ggb-host-{}", std::process::id()));
        let pipe = format!(r"\\.\pipe\ggbrowser-host-{}", std::process::id());
        let (sender, stop) = channel();
        let told = std::cell::Cell::new(false);
        let result = serve(
            &pipe,
            data.clone(),
            Vec::new(),
            &stop,
            || {
                let mut client = Client::connect(&pipe, RunBy::AlsoThisAccount).unwrap();
                assert!(matches!(client.ask(&Request::Status).unwrap(), Reply::Status(drives) if drives.is_empty()));
                let search = |text| Request::Search { text, limit: 1, order: Default::default() };
                let mut is_refused = |text| matches!(client.ask(&search(text)).unwrap(), Reply::Refused(_));
                assert!(!is_refused("a ".repeat(64)));
                assert!(is_refused("a ".repeat(65)));
                // The name can't be used twice, and the reason is told.
                let other =
                    serve(&pipe, data.clone(), Vec::new(), &channel().1, || panic!("two under one name"), || {});
                assert_eq!(other, Err(Fault::Taken));
                sender.send(()).unwrap();
            },
            || told.set(true),
        );
        assert!(told.get());
        assert_eq!(result, Ok(()));
        assert!(fs::read_to_string(data.join("service.log")).unwrap().contains("starting"));
        fs::remove_dir_all(&data).unwrap();
        // A folder that somebody else could have prepared.
        fs::create_dir(&data).unwrap();
        assert_eq!(
            serve(&pipe, data.clone(), Vec::new(), &stop, || panic!("it trusts the folder"), || {}),
            Err(Fault::Data)
        );
        fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn only_windows_can_start_it() {
        assert_eq!(run().unwrap_err().raw_os_error(), Some(1063));
    }

    #[test]
    fn finds_the_system_drive() {
        let system = std::env::var("SystemDrive").unwrap();
        assert!(drives().contains(&system), "{:?}", drives());
    }
}
