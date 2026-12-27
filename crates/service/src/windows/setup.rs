//! Installs and removes the service. Only the part that asks for permission runs in the app; the rest runs
//! as administrator, in this program.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, ERROR_SERVICE_SPECIFIC_ERROR, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows_sys::Win32::System::Console::FreeConsole;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_YESNO, MessageBoxW, SW_HIDE,
};

use crate::access::{check, is_private_folder, wide};
use crate::host::Fault;

/// What Windows calls the service.
pub const NAME: &str = "ggbrowser";
const TITLE: &str = "GGBrowser search service";
const ABOUT: &str =
    "Keeps a list of the files on this PC, so that GGBrowser can find them as you type. It doesn't use the network.";
const PROGRAM: &str = "ggb-service.exe";
/// As in `installer/ggbrowser.iss`.
const APP: &str = "App";
const LIST: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

/// Reading folder permissions, finding out who asks, passing through folders, and making a change journal.
/// Windows takes the rest away.
const RIGHTS: [&str; 4] =
    ["SeBackupPrivilege", "SeChangeNotifyPrivilege", "SeImpersonatePrivilege", "SeManageVolumePrivilege"];

/// How long starting and stopping may take. Stopping saves the lists.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

/// Where everything goes.
#[derive(Clone)]
pub struct Place {
    pub name: String,
    pub folder: PathBuf,
    pub data: PathBuf,
    /// The part of the registry that holds the list of installed programs.
    list: HKEY,
}

impl Place {
    /// Asks Windows instead of the environment, which the user's other programs can change.
    pub fn real() -> io::Result<Self> {
        Ok(Self {
            name: NAME.into(),
            folder: known(&FOLDERID_ProgramFiles)?.join("GGBrowser"),
            data: known(&FOLDERID_ProgramData)?.join("GGBrowser"),
            list: HKEY_LOCAL_MACHINE,
        })
    }

    fn program(&self) -> PathBuf {
        self.folder.join(PROGRAM)
    }

    /// The installer puts the app there, and lists it as one entry together with the service.
    fn has_app(&self) -> bool {
        self.folder.join(APP).exists()
    }

    fn key(&self) -> Vec<u16> {
        wide(format!(r"{LIST}\{}", self.name).as_ref())
    }
}

fn known(id: &windows_sys::core::GUID) -> io::Result<PathBuf> {
    let mut text = null_mut();
    // SAFETY: `text` is freed even after an error, as documented, and ends in zero after success.
    unsafe {
        let result = SHGetKnownFolderPath(id, 0, null_mut(), &mut text);
        let path = (result >= 0).then(|| {
            let length = (0..).take_while(|at| *text.add(*at) != 0).count();
            PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(text, length)))
        });
        CoTaskMemFree(text.cast());
        path.ok_or_else(|| io::Error::other("Windows doesn't say where programs go"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Permission = 1,
    Copy,
    Stop,
    Register,
    List,
    Start,
    /// The service itself refused, as in `Fault`.
    Data,
    Taken,
    Broken,
    Delete,
    DeleteData,
}

/// What went wrong, small enough for the exit code of a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Problem {
    pub step: Step,
    /// Windows' number for the error, or 0.
    pub error: u16,
}

impl Problem {
    fn code(self) -> u32 {
        (self.step as u32) << 16 | u32::from(self.error)
    }

    fn from_code(code: u32) -> Option<Self> {
        use Step::*;
        let steps = [Permission, Copy, Stop, Register, List, Start, Data, Taken, Broken, Delete, DeleteData];
        let step = steps.into_iter().find(|step| *step as u32 == code >> 16)?;
        Some(Self { step, error: code as u16 })
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.step {
            Step::Permission => "administrator rights are needed",
            Step::Copy => "the search service can't be copied",
            Step::Stop => "the old search service doesn't stop",
            Step::Register => "Windows didn't accept the search service",
            Step::List => "the search service can't be added to the list of installed apps",
            Step::Start => "the search service doesn't start",
            Step::Data => "the folder for its lists already exists and may belong to someone else",
            Step::Taken => "another program is using its name, or the search service is already running",
            Step::Broken => "the search service stopped right after its start",
            Step::Delete => "the search service can't be deleted",
            Step::DeleteData => "its lists of files can't be deleted",
        })?;
        if self.error == 0 {
            return Ok(());
        }
        let text = io::Error::from_raw_os_error(self.error.into()).to_string();
        let text = text.split(" (os error").next().unwrap_or_default().trim_end_matches('.');
        write!(f, " ({text}, error {})", self.error)
    }
}

type Done = Result<(), Problem>;

/// For `map_err`.
fn at(step: Step) -> impl Fn(io::Error) -> Problem {
    move |error| Problem { step, error: error.raw_os_error().unwrap_or(0) as u16 }
}

/// What Windows can do with services. Tests have their own, because the real one needs an administrator.
trait Services {
    fn exists(&self) -> io::Result<bool>;
    /// Also changes an existing one.
    fn register(&self, program: &Path) -> io::Result<()>;
    /// Returns once it runs.
    fn start(&self) -> Done;
    /// Returns once it has stopped. Nothing happens if it doesn't run or exist.
    fn stop(&self) -> io::Result<()>;
    fn delete(&self) -> io::Result<()>;
}

struct Handle(SC_HANDLE);

impl Handle {
    fn new(handle: SC_HANDLE) -> io::Result<Self> {
        if handle.is_null() { Err(io::Error::last_os_error()) } else { Ok(Self(handle)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open and used nowhere else.
        unsafe { CloseServiceHandle(self.0) };
    }
}

struct Windows {
    manager: Handle,
    name: Vec<u16>,
}

impl Windows {
    fn new(name: &str) -> io::Result<Self> {
        // SAFETY: null stands for this computer and its list of services.
        let manager =
            Handle::new(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE) })?;
        Ok(Self { manager, name: wide(name.as_ref()) })
    }

    fn open(&self) -> io::Result<Option<Handle>> {
        // SAFETY: the manager is open, and the name ends in zero.
        match Handle::new(unsafe { OpenServiceW(self.manager.0, self.name.as_ptr(), SERVICE_ALL_ACCESS) }) {
            Ok(service) => Ok(Some(service)),
            Err(error) if error.raw_os_error() == Some(1060) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn need(&self) -> io::Result<Handle> {
        self.open()?.ok_or_else(|| io::Error::from_raw_os_error(1060))
    }
}

fn status(service: &Handle) -> io::Result<SERVICE_STATUS> {
    let mut status = SERVICE_STATUS::default();
    // SAFETY: the service is open, and `status` is a live local.
    check(unsafe { QueryServiceStatus(service.0, &mut status) })?;
    Ok(status)
}

fn wait_for(service: &Handle, states: &[u32]) -> io::Result<SERVICE_STATUS> {
    let start = Instant::now();
    loop {
        let status = status(service)?;
        if states.contains(&status.dwCurrentState) {
            return Ok(status);
        }
        if start.elapsed() > PATIENCE {
            return Err(io::Error::from_raw_os_error(1053));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

impl Services for Windows {
    fn exists(&self) -> io::Result<bool> {
        Ok(self.open()?.is_some())
    }

    fn register(&self, program: &Path) -> io::Result<()> {
        // Without the quotes, Windows would also try `C:\Program.exe`.
        let command = wide(format!("\"{}\" service", program.display()).as_ref());
        let title = wide(TITLE.as_ref());
        let own = SERVICE_WIN32_OWN_PROCESS;
        // SAFETY: all texts end in zero and outlive the calls. Null means the system's own account, no
        // password, and no dependencies.
        let service = unsafe {
            match self.open()? {
                Some(service) => {
                    check(ChangeServiceConfigW(
                        service.0,
                        own,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        command.as_ptr(),
                        null(),
                        null_mut(),
                        null(),
                        wide("LocalSystem".as_ref()).as_ptr(),
                        null(),
                        title.as_ptr(),
                    ))?;
                    service
                }
                None => Handle::new(CreateServiceW(
                    self.manager.0,
                    self.name.as_ptr(),
                    title.as_ptr(),
                    SERVICE_ALL_ACCESS,
                    own,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    command.as_ptr(),
                    null(),
                    null_mut(),
                    null(),
                    null(),
                    null(),
                ))?,
            }
        };
        let mut about = wide(ABOUT.as_ref());
        let mut rights: Vec<u16> = RIGHTS.iter().flat_map(|right| wide(right.as_ref())).chain([0]).collect();
        let again = |seconds: u32| SC_ACTION { Type: SC_ACTION_RESTART, Delay: seconds * 1000 };
        // The last one counts for all that follow.
        let mut actions = [again(5), again(60), again(600)];
        let about = SERVICE_DESCRIPTIONW { lpDescription: about.as_mut_ptr() };
        let rights = SERVICE_REQUIRED_PRIVILEGES_INFOW { pmszRequiredPrivileges: rights.as_mut_ptr() };
        let failures = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 24 * 60 * 60,
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
            ..Default::default()
        };
        let also_errors = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: 1 };
        // SAFETY: each number goes with its struct, and everything they point to is still alive.
        unsafe {
            check(ChangeServiceConfig2W(service.0, SERVICE_CONFIG_DESCRIPTION, (&raw const about).cast()))?;
            check(ChangeServiceConfig2W(
                service.0,
                SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO,
                (&raw const rights).cast(),
            ))?;
            check(ChangeServiceConfig2W(service.0, SERVICE_CONFIG_FAILURE_ACTIONS, (&raw const failures).cast()))?;
            check(ChangeServiceConfig2W(
                service.0,
                SERVICE_CONFIG_FAILURE_ACTIONS_FLAG,
                (&raw const also_errors).cast(),
            ))
        }
    }

    fn start(&self) -> Done {
        let service = self.need().map_err(at(Step::Start))?;
        // SAFETY: the service is open, and it gets no words.
        check(unsafe { StartServiceW(service.0, 0, null()) }).map_err(at(Step::Start))?;
        let status = wait_for(&service, &[SERVICE_RUNNING, SERVICE_STOPPED]).map_err(at(Step::Start))?;
        if status.dwCurrentState == SERVICE_RUNNING {
            return Ok(());
        }
        let own = status.dwServiceSpecificExitCode;
        Err(match status.dwWin32ExitCode {
            ERROR_SERVICE_SPECIFIC_ERROR if own == Fault::Data as u32 => Problem { step: Step::Data, error: 0 },
            ERROR_SERVICE_SPECIFIC_ERROR if own == Fault::Taken as u32 => Problem { step: Step::Taken, error: 0 },
            ERROR_SERVICE_SPECIFIC_ERROR => Problem { step: Step::Broken, error: 0 },
            error => Problem { step: Step::Broken, error: error as u16 },
        })
    }

    fn stop(&self) -> io::Result<()> {
        let Some(service) = self.open()? else { return Ok(()) };
        if status(&service)?.dwCurrentState == SERVICE_START_PENDING {
            // It takes no orders until then.
            wait_for(&service, &[SERVICE_RUNNING, SERVICE_STOPPED])?;
        }
        let mut answer = SERVICE_STATUS::default();
        // SAFETY: the service is open, and `answer` is a live local.
        let asked = check(unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut answer) });
        // It may have stopped or be stopping already, which the wait finds out.
        match wait_for(&service, &[SERVICE_STOPPED]) {
            Ok(_) => Ok(()),
            Err(error) => asked.and(Err(error)),
        }
    }

    fn delete(&self) -> io::Result<()> {
        // SAFETY: the service is open.
        self.open()?.map_or(Ok(()), |service| check(unsafe { DeleteService(service.0) }))
    }
}

/// Deletes a program that may still be running for a moment, or that is this very program.
fn discard(program: &Path) -> io::Result<()> {
    let is_this = std::env::current_exe().is_ok_and(|this| this.as_os_str().eq_ignore_ascii_case(program));
    let start = Instant::now();
    loop {
        match fs::remove_file(program) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                if !is_this && start.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                // Windows deletes it at the next start. It needs another name first, because a new program
                // could be installed until then.
                let old = program.with_extension(format!("{}.old", std::process::id()));
                fs::rename(program, &old)?;
                let old = wide(old.as_os_str());
                // SAFETY: the name ends in zero, and null means deleting.
                return check(unsafe { MoveFileExW(old.as_ptr(), null(), MOVEFILE_DELAY_UNTIL_REBOOT) });
            }
            _ => return Ok(()),
        }
    }
}

/// Puts it in the list of installed apps, where it can be removed too.
fn add_to_list(place: &Place, size: usize) -> io::Result<()> {
    let program = place.program();
    let texts = [
        ("DisplayName", TITLE.to_owned()),
        ("DisplayVersion", env!("CARGO_PKG_VERSION").to_owned()),
        ("Publisher", "GGBrowser".to_owned()),
        ("InstallLocation", place.folder.display().to_string()),
        ("UninstallString", format!("\"{}\" remove --ask", program.display())),
    ];
    // Windows hides entries with this mark.
    let is_part = u32::from(place.has_app());
    let numbers =
        [("NoModify", 1), ("NoRepair", 1), ("EstimatedSize", size as u32 / 1024), ("SystemComponent", is_part)];
    let mut key = null_mut();
    let ok = |result: u32| if result == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(result as i32)) };
    // SAFETY: names end in zero, sizes are those of live buffers, and the key is closed once.
    unsafe {
        ok(RegCreateKeyExW(
            place.list,
            place.key().as_ptr(),
            0,
            null(),
            0,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        ))?;
        let mut result = Ok(());
        for (name, text) in &texts {
            let (name, text) = (wide(name.as_ref()), wide(text.as_ref()));
            let size = size_of_val(&*text) as u32;
            result = result.and(ok(RegSetValueExW(key, name.as_ptr(), 0, REG_SZ, text.as_ptr().cast(), size)));
        }
        for (name, number) in &numbers {
            let name = wide(name.as_ref());
            result = result.and(ok(RegSetValueExW(key, name.as_ptr(), 0, REG_DWORD, (number as *const u32).cast(), 4)));
        }
        RegCloseKey(key);
        result
    }
}

fn take_from_list(place: &Place) -> io::Result<()> {
    // SAFETY: the name ends in zero.
    match unsafe { RegDeleteTreeW(place.list, place.key().as_ptr()) } {
        0 | 2 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

/// This program, which nobody can change while it is being read.
fn this_program() -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(std::env::current_exe()?)?
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Also replaces an older one, and repairs a broken one. If it fails, everything is as before.
fn install_at(place: &Place, services: &dyn Services, bytes: &[u8]) -> Done {
    let program = place.program();
    let (new, old) = (program.with_extension("new"), program.with_extension("before"));
    let had_folder = place.folder.exists();
    fs::create_dir_all(&place.folder).map_err(at(Step::Copy))?;
    let mut had_program = false;
    let had_service = services.exists().map_err(at(Step::Register))?;
    let result = (|| {
        write(&new, bytes).map_err(at(Step::Copy))?;
        services.stop().map_err(at(Step::Stop))?;
        if program.exists() {
            fs::rename(&program, &old).map_err(at(Step::Copy))?;
            had_program = true;
        }
        fs::rename(&new, &program).map_err(at(Step::Copy))?;
        services.register(&program).map_err(at(Step::Register))?;
        add_to_list(place, bytes.len()).map_err(at(Step::List))?;
        services.start()
    })();
    if result.is_ok() {
        // The new one works. A leftover does no harm.
        let _ = discard(&old);
        return Ok(());
    }
    let _ = fs::remove_file(&new);
    // A service that was there keeps its place, even without a program, so that it can be repaired.
    if had_service {
        let _ = services.stop();
        if had_program && discard(&program).is_ok() && fs::rename(&old, &program).is_ok() {
            let _ = services.start();
        }
        return result;
    }
    let _ = services.stop();
    let _ = services.delete();
    let _ = take_from_list(place);
    let _ = discard(&program);
    if had_program {
        let _ = fs::rename(&old, &program);
    }
    if !had_folder {
        let _ = fs::remove_dir(&place.folder);
    }
    // The service made it when it started. Its lists are of no use now.
    let _ = delete_data(place);
    result
}

fn delete_data(place: &Place) -> io::Result<()> {
    match is_private_folder(&place.data) {
        Ok(true) => fs::remove_dir_all(&place.data),
        // The service never used it.
        Ok(false) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Goes on after an error, so that as little as possible stays, and tells the first one.
fn remove_at(place: &Place, services: &dyn Services) -> Done {
    let stopped = services.stop().map_err(at(Step::Stop));
    let deleted = services.delete().map_err(at(Step::Delete));
    // Otherwise something would run that has no program or lists any more.
    if deleted.is_err() {
        return stopped.and(deleted);
    }
    let program = discard(&place.program()).map_err(at(Step::Delete));
    // Stays if something else is in it.
    if fs::remove_dir(&place.folder).is_err() && place.folder.exists() && !place.has_app() {
        let folder = wide(place.folder.as_os_str());
        // SAFETY: the name ends in zero, and null means deleting. Windows only deletes an empty folder.
        unsafe { MoveFileExW(folder.as_ptr(), null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
    }
    let data = delete_data(place).map_err(at(Step::DeleteData));
    let list = take_from_list(place).map_err(at(Step::List));
    stopped.and(program).and(data).and(list)
}

/// Needs administrator rights, and changes nothing without them.
pub fn install() -> Done {
    let place = Place::real().map_err(at(Step::Copy))?;
    let services = Windows::new(&place.name).map_err(at(Step::Permission))?;
    install_at(&place, &services, &this_program().map_err(at(Step::Copy))?)
}

/// Needs administrator rights, and changes nothing without them.
pub fn remove() -> Done {
    let place = Place::real().map_err(at(Step::Delete))?;
    let services = Windows::new(&place.name).map_err(at(Step::Permission))?;
    remove_at(&place, &services)
}

/// For the end of the program that runs as administrator.
pub fn exit_code(result: Done) -> i32 {
    result.map_or_else(|problem| problem.code() as i32, |()| 0)
}

fn understand(code: u32) -> io::Result<bool> {
    match (code, Problem::from_code(code)) {
        (0, _) => Ok(true),
        (_, Some(problem)) => Err(io::Error::other(problem.to_string())),
        _ => Err(io::Error::other(format!("the setup program ended early (code {code:#x})"))),
    }
}

/// Has `program` do `word` (`install` or `remove`) as administrator, for which Windows asks the user.
/// `false` if they said no. `window` is where the question belongs, or 0.
pub fn ask_and_run(program: &Path, word: &str, window: usize) -> io::Result<bool> {
    if !program.is_file() {
        return Err(io::Error::other(format!("{PROGRAM} is missing beside the app")));
    }
    let (verb, file, words) = (wide("runas".as_ref()), wide(program.as_os_str()), wide(word.as_ref()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: window as _,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: words.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: all texts end in zero and outlive the call. The process is closed once, and COM is only
    // given back if it was taken.
    unsafe {
        let com = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let started = check(ShellExecuteExW(&mut info));
        if com >= 0 {
            CoUninitialize();
        }
        match started {
            Err(error) if error.raw_os_error() == Some(ERROR_CANCELLED as i32) => return Ok(false),
            other => other?,
        }
        if info.hProcess.is_null() {
            return Err(io::Error::other("Windows didn't start the setup program"));
        }
        let mut code = 0;
        let waited = WaitForSingleObject(info.hProcess, INFINITE);
        let ended = check(GetExitCodeProcess(info.hProcess, &mut code));
        CloseHandle(info.hProcess);
        if waited != WAIT_OBJECT_0 {
            return Err(io::Error::other("the setup program can't be followed"));
        }
        ended?;
        understand(code)
    }
}

/// For the list of installed apps, which runs this without administrator rights and without a window.
pub fn ask_and_remove() {
    let title = wide(TITLE.as_ref());
    let show = |text: &str, kind| {
        let text = wide(text.as_ref());
        // SAFETY: both texts end in zero, and null means no other window.
        unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), kind) }
    };
    // SAFETY: takes nothing. The console, if there is one, belongs only to this program.
    unsafe { FreeConsole() };
    let question = "Remove the search service and its lists of files?\n\nYour files stay as they are, and GGBrowser can still browse.";
    if show(question, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) != IDYES {
        return;
    }
    let result = std::env::current_exe().and_then(|program| ask_and_run(&program, "remove", 0));
    match result {
        Ok(true) => show("The search service was removed.", MB_ICONINFORMATION),
        Ok(false) => show("Nothing was changed, because permission wasn't given.", MB_ICONINFORMATION),
        Err(error) => show(&format!("Removing it didn't work: {error}."), MB_ICONERROR),
    };
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Keeps what Windows would, and fails where it is told to.
    #[derive(Default)]
    struct Fake {
        /// The program, once registered.
        service: RefCell<Option<PathBuf>>,
        /// The bytes that run.
        running: RefCell<Option<Vec<u8>>>,
        fails_at: Option<Step>,
        /// A program with these bytes doesn't start.
        bad: Vec<u8>,
    }

    impl Fake {
        fn fail(&self, step: Step) -> io::Result<()> {
            if self.fails_at == Some(step) { Err(io::Error::from_raw_os_error(5)) } else { Ok(()) }
        }
    }

    impl Services for Fake {
        fn exists(&self) -> io::Result<bool> {
            Ok(self.service.borrow().is_some())
        }
        fn register(&self, program: &Path) -> io::Result<()> {
            *self.service.borrow_mut() = Some(program.into());
            self.fail(Step::Register)
        }
        fn start(&self) -> Done {
            let program = self.service.borrow().clone().expect("starting what isn't there");
            let bytes = fs::read(program).unwrap();
            if bytes == self.bad {
                return Err(Problem { step: Step::Taken, error: 0 });
            }
            *self.running.borrow_mut() = Some(bytes);
            Ok(())
        }
        fn stop(&self) -> io::Result<()> {
            self.fail(Step::Stop)?;
            *self.running.borrow_mut() = None;
            Ok(())
        }
        fn delete(&self) -> io::Result<()> {
            self.fail(Step::Delete)?;
            *self.service.borrow_mut() = None;
            Ok(())
        }
    }

    struct Test(PathBuf, Place);

    impl Test {
        fn new(name: &str) -> Self {
            let id = format!("ggbrowser-test-{name}-{}", std::process::id());
            let top = std::env::temp_dir().join(&id);
            fs::create_dir(&top).unwrap();
            let place =
                Place { name: id, folder: top.join("programs"), data: top.join("data"), list: HKEY_CURRENT_USER };
            Self(top, place)
        }

        fn is_listed(&self) -> bool {
            let mut key = null_mut();
            // SAFETY: the name ends in zero, and the key is closed if it was opened.
            unsafe {
                let found = RegOpenKeyExW(self.1.list, self.1.key().as_ptr(), 0, KEY_READ, &mut key) == 0;
                if found {
                    RegCloseKey(key);
                }
                found
            }
        }

        fn text(&self, name: &str) -> String {
            let (key, name) = (self.1.key(), wide(name.as_ref()));
            let mut text = [0u16; 512];
            let mut size = size_of_val(&text) as u32;
            // SAFETY: names end in zero, and the size is that of the buffer.
            let result = unsafe {
                let to = text.as_mut_ptr().cast();
                RegGetValueW(self.1.list, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, null_mut(), to, &mut size)
            };
            assert_eq!(result, 0);
            String::from_utf16_lossy(&text[..size as usize / 2 - 1])
        }

        fn number(&self, name: &str) -> u32 {
            let (key, name) = (self.1.key(), wide(name.as_ref()));
            let (mut number, mut size) = (0u32, 4);
            // SAFETY: names end in zero, and the size is that of the number.
            let result = unsafe {
                let to = (&raw mut number).cast();
                RegGetValueW(self.1.list, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, null_mut(), to, &mut size)
            };
            assert_eq!(result, 0);
            number
        }

        fn files(&self) -> Vec<String> {
            let Ok(folder) = fs::read_dir(&self.1.folder) else { return Vec::new() };
            folder.map(|file| file.unwrap().file_name().into_string().unwrap()).collect()
        }

        fn is_clean(&self) -> bool {
            !self.is_listed() && !self.1.folder.exists()
        }
    }

    impl Drop for Test {
        fn drop(&mut self) {
            let _ = take_from_list(&self.1);
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn installs_replaces_and_removes() {
        let test = Test::new("whole");
        let services = Fake { bad: b"bad".into(), ..Fake::default() };
        install_at(&test.1, &services, b"one").unwrap();
        assert_eq!(services.running.borrow().as_deref(), Some(&b"one"[..]));
        assert_eq!(test.files(), [PROGRAM]);
        assert_eq!(test.text("DisplayName"), TITLE);
        assert_eq!(test.text("UninstallString"), format!("\"{}\" remove --ask", test.1.program().display()));
        // Over an older one.
        install_at(&test.1, &services, b"two").unwrap();
        assert_eq!(services.running.borrow().as_deref(), Some(&b"two"[..]));
        assert_eq!(test.files(), [PROGRAM]);
        // One that doesn't work leaves the older one running.
        assert_eq!(install_at(&test.1, &services, b"bad").unwrap_err().step, Step::Taken);
        assert_eq!(services.running.borrow().as_deref(), Some(&b"two"[..]));
        assert_eq!(test.files(), [PROGRAM]);
        assert!(test.is_listed());

        // Beside the installed app, the service has no entry of its own, and the app stays.
        assert_eq!(test.number("SystemComponent"), 0);
        fs::create_dir(test.1.folder.join(APP)).unwrap();
        install_at(&test.1, &services, b"two").unwrap();
        assert_eq!(test.number("SystemComponent"), 1);
        remove_at(&test.1, &services).unwrap();
        assert_eq!(test.files(), [APP]);
        fs::remove_dir(test.1.folder.join(APP)).unwrap();
        install_at(&test.1, &services, b"two").unwrap();

        // Another person's folder of that name isn't touched, and neither are other files beside the program.
        fs::create_dir(&test.1.data).unwrap();
        fs::write(test.1.data.join("mine"), "").unwrap();
        fs::write(test.1.folder.join("other"), "").unwrap();
        remove_at(&test.1, &services).unwrap();
        assert!(!test.is_listed());
        assert!(services.service.borrow().is_none() && services.running.borrow().is_none());
        assert_eq!(test.files(), ["other"]);
        assert!(test.1.data.join("mine").exists());
        // Nothing to do is no error.
        fs::remove_file(test.1.folder.join("other")).unwrap();
        remove_at(&test.1, &services).unwrap();
        assert!(test.is_clean());
    }

    #[test]
    fn a_failed_first_time_leaves_nothing() {
        let test = Test::new("fails");
        for (fails_at, bad, step) in
            [(Some(Step::Register), &b""[..], Step::Register), (None, &b"one"[..], Step::Taken)]
        {
            let services = Fake { fails_at, bad: bad.into(), ..Fake::default() };
            assert_eq!(install_at(&test.1, &services, b"one").unwrap_err().step, step);
            assert!(test.is_clean(), "{step:?}");
            assert!(services.service.borrow().is_none());
        }
        // The list can't be written: its name is taken by something else.
        let broken = Place { list: null_mut(), ..test.1.clone() };
        assert_eq!(install_at(&broken, &Fake::default(), b"one").unwrap_err().step, Step::List);
        assert!(test.is_clean());
    }

    #[test]
    fn a_service_that_stays_keeps_its_program() {
        let test = Test::new("stays");
        let mut services = Fake::default();
        install_at(&test.1, &services, b"one").unwrap();
        services.fails_at = Some(Step::Delete);
        assert_eq!(remove_at(&test.1, &services), Err(Problem { step: Step::Delete, error: 5 }));
        assert_eq!(test.files(), [PROGRAM]);
        assert!(test.is_listed());
        services.fails_at = Some(Step::Stop);
        assert_eq!(install_at(&test.1, &services, b"two").unwrap_err().step, Step::Stop);
        assert_eq!(fs::read(test.1.program()).unwrap(), b"one");
        assert_eq!(test.files(), [PROGRAM]);
    }

    /// The real thing, which must do nothing at all for someone who isn't an administrator.
    #[test]
    fn needs_an_administrator() {
        // SAFETY: takes nothing.
        assert_eq!(unsafe { IsUserAnAdmin() }, 0, "don't run the tests as administrator");
        let place = Place::real().unwrap();
        let there = [&place.folder, &place.data].map(|path| path.exists());
        assert_eq!(install().unwrap_err(), Problem { step: Step::Permission, error: 5 });
        assert_eq!(remove().unwrap_err(), Problem { step: Step::Permission, error: 5 });
        assert_eq!([&place.folder, &place.data].map(|path| path.exists()), there);
    }

    #[test]
    fn reasons_survive_as_a_number() {
        for step in (1..12).map(|step| step << 16 | 5) {
            let problem = Problem::from_code(step).unwrap();
            assert_eq!(problem.code(), step);
        }
        assert!(understand(0).unwrap());
        let text = understand((Step::Copy as u32) << 16 | 5).unwrap_err().to_string();
        assert!(text.starts_with("the search service can't be copied (") && text.ends_with(", error 5)"), "{text}");
        assert!(understand(0xc000_0005).unwrap_err().to_string().contains("ended early"));
        assert!(understand(1).is_err());
    }

    /// `ShellExecuteExW` with a program that isn't there must not ask the user anything.
    #[test]
    fn a_missing_program_is_told() {
        let error = ask_and_run(Path::new(r"C:\not there\ggb-service.exe"), "install", 0).unwrap_err();
        assert!(error.to_string().contains("missing"));
    }
}
