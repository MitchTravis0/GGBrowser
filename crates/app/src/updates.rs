//! New versions of the app: asking whether there is one, and installing it if the user wants that.
//!
//! Only this part goes online, and only after the user allowed it or asked for it. A release has a small text file
//! with a signature. Nothing is installed that the owner of our key didn't sign, whoever controls the web page.

use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    pub fn read(text: &str) -> Option<Self> {
        let part = |text: &str| text.parse().ok().filter(|number: &u32| number.to_string() == text);
        let mut parts = text.split('.');
        let version = Self(part(parts.next()?)?, part(parts.next()?)?, part(parts.next()?)?);
        parts.next().is_none().then_some(version)
    }

    pub fn ours() -> Self {
        Self::read(env!("CARGO_PKG_VERSION")).expect("our own version")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, out: &mut fmt::Formatter) -> fmt::Result {
        write!(out, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// A newer version, as the signed text describes it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct New {
    pub version: Version,
    pub size: usize,
    /// SHA-256 of the setup file.
    pub hash: [u8; 32],
}

/// Where people can read what changed.
pub fn page(version: Version) -> String {
    format!("https://github.com/MitchTravis0/GGBrowser/releases/tag/v{version}")
}

/// The first signed line, which also says how to read the rest.
const FIRST_LINE: &str = "ggbrowser update 1";
/// Of the text, and of the setup file.
const MOST_TEXT: usize = 4096;
const MOST: usize = 200 << 20;

/// Reads the text about a version, without its signature.
fn describe(signed: &str) -> Option<New> {
    let mut lines = signed.lines();
    (lines.next()? == FIRST_LINE).then_some(())?;
    let version = Version::read(lines.next()?.strip_prefix("version ")?)?;
    let size = lines.next()?.strip_prefix("size ")?.parse().ok().filter(|size| (1..=MOST).contains(size))?;
    let hash = bytes(lines.next()?.strip_prefix("sha256 ")?)?;
    Some(New { version, size, hash })
}

/// From hexadecimal digits.
fn bytes<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut all = [0; N];
    for (at, one) in all.iter_mut().enumerate() {
        *one = u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok()?;
    }
    Some(all)
}

/// What installed this app, if that also has to update it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Package {
    /// For Debian, Ubuntu and systems based on them.
    Deb,
    /// Built by the user with `makepkg` from the newest state.
    ArchGit,
}

impl Package {
    pub fn read(name: &str) -> Option<Self> {
        match name.trim_end() {
            "deb" => Some(Self::Deb),
            "arch-git" => Some(Self::ArchGit),
            _ => None,
        }
    }

    /// What the user does to get this version, and the command for it.
    pub fn how(self, new: Version) -> (&'static str, String) {
        match self {
            Self::Deb => (
                "Download the .deb file, then run this in the folder where it is:",
                format!("sudo apt install ./ggbrowser_{new}_amd64.deb"),
            ),
            // makepkg writes the number of the version into PKGBUILD, and git doesn't pull over that.
            Self::ArchGit => {
                ("Run this in the folder where you built it:", "git restore PKGBUILD && git pull && makepkg -si".into())
            }
        }
    }
}

/// Checking and installing happen on another thread, and may take long.
pub trait Updater: Send + Sync {
    fn check(&self) -> io::Result<Option<New>>;
    /// Calls `asking` once everything is there and the system asks for permission. If it works, the installer closes
    /// this window. `false` if nothing was installed, usually because the user said no.
    fn install(&self, new: &New, asking: &dyn Fn()) -> io::Result<bool>;
    /// If this app can't replace itself. Then it only says how to update, and never installs.
    fn package(&self) -> Option<Package> {
        None
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum Stage {
    #[default]
    Idle,
    Checking,
    Found(New),
    Loading(New),
    /// Windows asks for permission, or the installer is at work.
    Installing(New),
}

pub enum News {
    /// Whether the user asked, and what came of it.
    Checked(bool, io::Result<Option<New>>),
    Asking,
    Installed(io::Result<bool>),
}

pub struct Updates {
    updater: Arc<dyn Updater>,
    pub stage: Stage,
    news: (Sender<News>, Receiver<News>),
}

impl Updates {
    pub fn new(updater: Arc<dyn Updater>) -> Self {
        Self { updater, stage: Stage::Idle, news: channel() }
    }

    fn on_a_thread(&self, ctx: &egui::Context, work: impl FnOnce(&dyn Updater, &dyn Fn(News)) + Send + 'static) {
        let (updater, news, ctx) = (self.updater.clone(), self.news.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            work(&*updater, &|one| {
                let _ = news.send(one);
                ctx.request_repaint();
            });
        });
    }

    pub fn package(&self) -> Option<Package> {
        self.updater.package()
    }

    /// Does nothing while something is going on.
    pub fn check(&mut self, by_hand: bool, ctx: &egui::Context) {
        if matches!(self.stage, Stage::Idle | Stage::Found(_)) {
            self.stage = Stage::Checking;
            self.on_a_thread(ctx, move |updater, tell| tell(News::Checked(by_hand, updater.check())));
        }
    }

    pub fn install(&mut self, ctx: &egui::Context) {
        if self.package().is_none()
            && let Stage::Found(new) = &self.stage
        {
            let new = new.clone();
            self.stage = Stage::Loading(new.clone());
            self.on_a_thread(ctx, move |updater, tell| {
                let done = updater.install(&new, &|| tell(News::Asking));
                tell(News::Installed(done));
            });
        }
    }

    /// The next thing that happened, already taken over into the stage.
    pub fn receive(&mut self) -> Option<News> {
        let news = self.news.1.try_recv().ok()?;
        self.stage = match (std::mem::take(&mut self.stage), &news) {
            (_, News::Checked(_, Ok(Some(new)))) => Stage::Found(new.clone()),
            (_, News::Checked(..)) => Stage::Idle,
            (Stage::Loading(new), News::Asking) => Stage::Installing(new),
            // It can be tried again.
            (Stage::Loading(new) | Stage::Installing(new), News::Installed(_)) => Stage::Found(new),
            (stage, _) => stage,
        };
        Some(news)
    }
}

/// Says what it is told to, and neither goes online nor installs anything.
pub struct StandIn {
    /// Each check takes one from the end, at once.
    pub finds: std::sync::Mutex<Vec<io::Result<Option<New>>>>,
    /// The same for what comes of installing.
    pub installs: std::sync::Mutex<Vec<io::Result<bool>>>,
    pub takes: std::time::Duration,
    pub package: Option<Package>,
}

impl StandIn {
    pub fn new(version: Version, takes: std::time::Duration) -> Self {
        let new = New { version, size: 1, hash: [0; 32] };
        Self { finds: vec![Ok(Some(new))].into(), installs: Vec::new().into(), takes, package: None }
    }
}

impl Updater for StandIn {
    fn check(&self) -> io::Result<Option<New>> {
        self.finds.lock().unwrap().pop().unwrap_or(Ok(None))
    }

    fn install(&self, _: &New, asking: &dyn Fn()) -> io::Result<bool> {
        std::thread::sleep(self.takes);
        asking();
        std::thread::sleep(self.takes);
        self.installs.lock().unwrap().pop().unwrap_or(Ok(false))
    }

    fn package(&self) -> Option<Package> {
        self.package
    }
}

/// Learns about releases from GitHub. The package of the system installs them, so nothing is downloaded here.
#[cfg(target_os = "linux")]
pub use looking::Real;

#[cfg(target_os = "linux")]
mod looking {
    use std::io::{self, Read};
    use std::process::{Command, Stdio};

    use super::{MOST_TEXT, New, Package, Updater, Version, describe};

    /// Every package of ours has this file, with the name of its kind.
    const KIND: &str = "/usr/lib/ggbrowser/package";

    pub struct Real {
        /// Without `/` at the end.
        page: String,
        protocol: &'static str,
        ours: Version,
        package: Package,
    }

    impl Real {
        /// `None` if this app isn't from one of our packages, because then we don't know how it is updated.
        pub fn new() -> Option<Self> {
            (std::env::current_exe().ok()?.to_str()? == "/usr/bin/ggbrowser").then_some(())?;
            Some(Self {
                page: "https://github.com/MitchTravis0/GGBrowser/releases".into(),
                protocol: "=https",
                ours: Version::ours(),
                package: Package::read(&std::fs::read_to_string(KIND).ok()?)?,
            })
        }

        /// With the program `curl`, which our packages ask for. It knows the certificates and proxies of the system.
        fn get(&self, path: &str) -> io::Result<Vec<u8>> {
            let mut curl = Command::new("curl")
                // First, or it would read the user's own settings for it.
                .args(["--disable", "--silent", "--fail", "--location", "--max-redirs", "5"])
                // Also where it is led from there.
                .args(["--proto", self.protocol])
                .args(["--connect-timeout", "15", "--max-time", "30", "--user-agent", "GGBrowser"])
                .args(["--write-out", "%{stderr}%{http_code}"])
                .arg(format!("{}/{path}", self.page))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| match error.kind() {
                    io::ErrorKind::NotFound => io::Error::other("the program curl is missing"),
                    _ => error,
                })?;
            let mut text = Vec::new();
            let read = curl.stdout.take().expect("it is piped").take(MOST_TEXT as u64 + 1).read_to_end(&mut text);
            if text.len() > MOST_TEXT {
                let _ = curl.kill();
            }
            let output = curl.wait_with_output()?;
            read?;
            if text.len() > MOST_TEXT {
                return Err(io::Error::other("the answer is too long"));
            }
            let status = String::from_utf8_lossy(&output.stderr);
            Err(io::Error::other(match output.status.code() {
                Some(0) => return Ok(text),
                Some(22) if status.ends_with("404") => return Err(io::ErrorKind::NotFound.into()),
                Some(22) => format!("GitHub answered with error {}", status.trim()),
                Some(5..=7) => "there is no connection to GitHub".into(),
                Some(28) => "GitHub takes too long to answer".into(),
                Some(35 | 51 | 58 | 60 | 77 | 83) => "the connection to GitHub isn't secure".into(),
                code => format!("the connection failed (error {})", code.unwrap_or(-1)),
            }))
        }
    }

    impl Updater for Real {
        fn check(&self) -> io::Result<Option<New>> {
            let text = match self.get("latest/download/update.txt") {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(io::Error::other("there is no release to compare with"));
                }
                text => text?,
            };
            // The first line is the signature. It isn't needed, because all that is used is the number of the version:
            // nothing is installed from here, and the commands that we show don't come from there.
            let text = String::from_utf8(text).ok();
            let new = text.as_deref().and_then(|text| describe(text.split_once('\n')?.1));
            let new = new.ok_or_else(|| io::Error::other("the description of the newest version can't be read"))?;
            Ok((new.version > self.ours).then_some(new))
        }

        fn install(&self, _: &New, _: &dyn Fn()) -> io::Result<bool> {
            Ok(false)
        }

        fn package(&self) -> Option<Package> {
            Some(self.package)
        }
    }

    #[cfg(test)]
    mod tests {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        use super::*;

        /// Answers each request with the next of these, and gives an updater that asks there.
        fn serve(answers: Vec<String>) -> Real {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let page = format!("http://{}/releases", listener.local_addr().unwrap());
            std::thread::spawn(move || {
                for answer in answers {
                    let mut stream = listener.accept().unwrap().0;
                    let lines = BufReader::new(stream.try_clone().unwrap()).lines().map(Result::unwrap);
                    let lines: Vec<String> = lines.take_while(|line| !line.is_empty()).collect();
                    assert!(lines[0].starts_with("GET /releases/latest/download/update.txt "), "{}", lines[0]);
                    // It says nothing about the user or the system.
                    let names: Vec<String> =
                        lines[1..].iter().map(|line| line.split(':').next().unwrap().to_lowercase()).collect();
                    assert_eq!(names, ["host", "user-agent", "accept"]);
                    assert!(lines.iter().any(|line| line.ends_with(": GGBrowser")));
                    // The other side may have had enough.
                    let _ = stream.write_all(answer.as_bytes());
                }
            });
            Real { page, protocol: "=http", ours: Version(0, 2, 0), package: Package::Deb }
        }

        fn ok(text: &str) -> String {
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len())
        }

        #[test]
        fn looks_for_a_version() {
            let text = |version: &str| {
                format!(
                    "{}\nggbrowser update 1\nversion {version}\nsize 5\nsha256 {}\n",
                    "a".repeat(128),
                    "b".repeat(64)
                )
            };
            let error = |status: &str| format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let endless = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{}", "x".repeat(1 << 20));
            let elsewhere = |to: &str| {
                format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            };
            let real = serve(vec![
                ok(&text("0.10.0")),
                ok(&text("0.2.0")),
                ok(&text("0.1.9")),
                elsewhere("/releases/latest/download/update.txt?again"),
            ]);
            assert_eq!(real.check().unwrap().unwrap().version, Version(0, 10, 0));
            // Not for the same version or an older one.
            assert_eq!(real.check().unwrap(), None);
            assert_eq!(real.check().unwrap(), None);
            drop(real);

            let bad = [
                (error("404 Not Found"), "no release"),
                (error("503 Busy"), "error 503"),
                (endless, "too long"),
                (ok(""), "can't be read"),
                (ok("<html>\nSign in to this network"), "can't be read"),
                (ok(&text("9.0.0; rm -rf ~")), "can't be read"),
                (ok(&text("9.0.0").replace("update 1", "update 2")), "can't be read"),
                // Never to another kind of address, such as a file.
                (elsewhere("file:///etc/passwd"), "failed (error 1)"),
            ];
            let real = serve(bad.iter().map(|(answer, _)| answer.clone()).collect());
            for (_, words) in &bad {
                let error = real.check().unwrap_err().to_string();
                assert!(error.contains(words), "{words}: {error}");
            }
            // Nobody listens there any more.
            let gone = Real { page: "http://127.0.0.1:1/releases".into(), ..real };
            assert!(gone.check().unwrap_err().to_string().contains("no connection"));
        }

        #[test]
        fn only_for_our_packages() {
            // This test isn't the installed app.
            assert!(Real::new().is_none());
        }

        /// Goes online, so only when wanted.
        #[test]
        #[ignore = "asks GitHub"]
        fn a_real_download() {
            let page = "https://github.com/MitchTravis0/GGBrowser/releases".into();
            let real = Real { page, protocol: "=https", ours: Version(0, 0, 0), package: Package::Deb };
            assert!(real.check().unwrap().unwrap().version >= Version(0, 1, 0));
        }
    }
}

/// Gets releases from GitHub.
#[cfg(windows)]
pub use real::Real;

#[cfg(windows)]
mod real {
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, Read};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Networking::WinHttp::*;
    use windows_sys::Win32::Security::Cryptography::*;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    use super::{MOST, MOST_TEXT, New, Updater, Version, bytes};

    /// The public half of the key that signs releases: X and Y of a point on P-256.
    const KEY: &str = include_str!("../../../installer/update-key.txt");
    /// For a whole download.
    const LONGEST: Duration = Duration::from_secs(15 * 60);

    pub struct Real {
        /// Without `/` at the end.
        host: String,
        port: u16,
        is_secure: bool,
        path: String,
        key: [u8; 64],
        ours: Version,
        /// For the setup file. Only ours.
        folder: PathBuf,
    }

    impl Real {
        /// `None` unless the installer put this app here, because only then can it be replaced.
        pub fn new() -> Option<Self> {
            let is_installed = std::env::current_exe().ok()?.with_file_name("unins000.exe").is_file();
            is_installed.then_some(())?;
            Some(Self {
                host: "github.com".into(),
                port: 443,
                is_secure: true,
                path: "/MitchTravis0/GGBrowser/releases".into(),
                key: bytes(KEY.trim())?,
                ours: Version::ours(),
                folder: crate::unfinished::folder()?.join("update"),
            })
        }

        fn get(&self, path: &str, most: usize) -> io::Result<Vec<u8>> {
            let (host, path) = (wide(&self.host), wide(&format!("{}/{path}", self.path)));
            let start = Instant::now();
            // SAFETY: all texts end in zero, and they and the buffers outlive the calls. `Handle` closes each handle
            // once, the request before the connection before the session.
            unsafe {
                let agent = wide("GGBrowser");
                let session =
                    Handle::new(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
                check(WinHttpSetTimeouts(session.0, 15_000, 15_000, 15_000, 30_000))?;
                let connection = Handle::new(WinHttpConnect(session.0, host.as_ptr(), self.port, 0))?;
                let flags = if self.is_secure { WINHTTP_FLAG_SECURE } else { 0 };
                // It follows to other pages, but never from a secure one to one that isn't.
                let request = Handle::new(WinHttpOpenRequest(
                    connection.0,
                    wide("GET").as_ptr(),
                    path.as_ptr(),
                    null(),
                    null(),
                    null(),
                    flags,
                ))?;
                let without = WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
                check(WinHttpSetOption(
                    request.0,
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    (&raw const without).cast(),
                    size_of::<u32>() as u32,
                ))?;
                check(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
                check(WinHttpReceiveResponse(request.0, null_mut()))?;
                let (mut status, mut size) = (0_u32, size_of::<u32>() as u32);
                check(WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    null(),
                    (&raw mut status).cast(),
                    &mut size,
                    null_mut(),
                ))?;
                match status {
                    200 => {}
                    404 => return Err(io::ErrorKind::NotFound.into()),
                    _ => return Err(io::Error::other(format!("GitHub answered with error {status}"))),
                }
                let (mut all, mut part) = (Vec::new(), vec![0_u8; 64 << 10]);
                loop {
                    let mut got = 0;
                    check(WinHttpReadData(request.0, part.as_mut_ptr().cast(), part.len() as u32, &mut got))?;
                    if got == 0 {
                        return Ok(all);
                    }
                    all.extend_from_slice(&part[..got as usize]);
                    if all.len() > most {
                        return Err(io::Error::other("the answer is too long"));
                    }
                    if start.elapsed() > LONGEST {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                }
            }
        }

        /// The setup file on the disk, and a hold on it: nobody can change or replace it until that is dropped.
        fn load(&self, new: &New) -> io::Result<(PathBuf, File)> {
            // Not "latest", because that can be another one by now.
            let all = self.get(&format!("download/v{}/GGBrowser-Setup.exe", new.version), new.size)?;
            let wrong = || io::Error::other("the download doesn't match its signature, so it wasn't used");
            if all.len() != new.size || sha256(&all)? != new.hash {
                return Err(wrong());
            }
            fs::create_dir_all(&self.folder)?;
            let file = self.folder.join("GGBrowser-Setup.exe");
            fs::write(&file, &all)?;
            // Someone could have changed it since, so what counts is what is there under the hold.
            let mut hold = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&file)?;
            let mut there = Vec::with_capacity(new.size);
            (&mut hold).take(MOST as u64).read_to_end(&mut there)?;
            if sha256(&there)? != new.hash { Err(wrong()) } else { Ok((file, hold)) }
        }
    }

    impl Updater for Real {
        fn check(&self) -> io::Result<Option<New>> {
            // From the last update. Another window may be using it, and then it stays.
            let _ = fs::remove_dir_all(&self.folder);
            let text = match self.get("latest/download/update.txt", MOST_TEXT) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(io::Error::other("there is no release that can be installed this way"));
                }
                text => text?,
            };
            let new = read(&text, &self.key)?;
            Ok((new.version > self.ours).then_some(new))
        }

        fn install(&self, new: &New, asking: &dyn Fn()) -> io::Result<bool> {
            let (file, _hold) = self.load(new)?;
            asking();
            // It asks for permission itself. Only then does it know who we are, and can start the new version without
            // administrator rights. It shows its progress, and closes all windows of the app before it changes files.
            let status = std::process::Command::new(&file)
                .args(["/SILENT", "/NORESTART", "/REOPEN=1"])
                .current_dir(&self.folder)
                .status()?;
            match status.code() {
                Some(0) => Ok(true),
                // Before anything was changed: it could not start, for example without permission, or was cancelled.
                Some(1 | 2) => Ok(false),
                code => Err(io::Error::other(format!("the installer ended with error {}", code.unwrap_or(-1)))),
            }
        }
    }

    /// Reads a text that starts with the signature of the rest. Looks at nothing else before that is right.
    fn read(text: &[u8], key: &[u8; 64]) -> io::Result<New> {
        let wrong = || io::Error::other("the description of the new version isn't signed by GGBrowser");
        let end = text.iter().position(|byte| *byte == b'\n').ok_or_else(wrong)?;
        let (signature, signed) = (&text[..end], &text[end + 1..]);
        let signature = std::str::from_utf8(signature).ok().and_then(bytes::<64>).ok_or_else(wrong)?;
        if !is_signed(signed, &signature, key)? {
            return Err(wrong());
        }
        std::str::from_utf8(signed)
            .ok()
            .and_then(super::describe)
            .ok_or_else(|| io::Error::other("this version is too old to read the description of the new one"))
    }

    fn sha256(bytes: &[u8]) -> io::Result<[u8; 32]> {
        let mut hash = [0; 32];
        let size = u32::try_from(bytes.len()).map_err(io::Error::other)?;
        // SAFETY: the lengths belong to the buffers, and the algorithm is one of those that are always there.
        let status =
            unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, null(), 0, bytes.as_ptr(), size, hash.as_mut_ptr(), 32) };
        if status == 0 { Ok(hash) } else { Err(io::Error::other(format!("hashing failed ({status:#x})"))) }
    }

    /// ECDSA on P-256 with SHA-256.
    fn is_signed(bytes: &[u8], signature: &[u8; 64], key: &[u8; 64]) -> io::Result<bool> {
        let hash = sha256(bytes)?;
        let mut blob = Vec::with_capacity(72);
        blob.extend(BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
        blob.extend(32_u32.to_le_bytes());
        blob.extend(key);
        let mut handle = null_mut();
        // SAFETY: the lengths belong to the buffers, and the key is given back once if it was made.
        unsafe {
            let status = BCryptImportKeyPair(
                BCRYPT_ECDSA_P256_ALG_HANDLE,
                null_mut(),
                BCRYPT_ECCPUBLIC_BLOB,
                &mut handle,
                blob.as_ptr(),
                blob.len() as u32,
                0,
            );
            if status != 0 {
                return Err(io::Error::other(format!("the key can't be used ({status:#x})")));
            }
            let status = BCryptVerifySignature(handle, null(), hash.as_ptr(), 32, signature.as_ptr(), 64, 0);
            BCryptDestroyKey(handle);
            Ok(status == 0)
        }
    }

    struct Handle(*mut core::ffi::c_void);

    impl Handle {
        fn new(handle: *mut core::ffi::c_void) -> io::Result<Self> {
            if handle.is_null() { Err(describe(io::Error::last_os_error())) } else { Ok(Self(handle)) }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: it is open, and nothing else closes it.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }

    fn check(done: i32) -> io::Result<()> {
        if done == 0 { Err(describe(io::Error::last_os_error())) } else { Ok(()) }
    }

    /// Windows has no texts for these in the usual place.
    fn describe(error: io::Error) -> io::Error {
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_WINHTTP_NAME_NOT_RESOLVED | ERROR_WINHTTP_CANNOT_CONNECT | ERROR_WINHTTP_CONNECTION_ERROR) => {
                io::Error::other("there is no connection to GitHub")
            }
            Some(ERROR_WINHTTP_TIMEOUT) => io::Error::other("GitHub takes too long to answer"),
            Some(ERROR_WINHTTP_SECURE_FAILURE) => io::Error::other("the connection to GitHub isn't secure"),
            Some(code @ 12000..=12200) => io::Error::other(format!("the connection failed (error {code})")),
            _ => error,
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    #[cfg(test)]
    mod tests {
        use std::collections::HashMap;
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::path::Path;
        use std::process::Command;
        use std::sync::{Arc, Mutex};

        use super::*;

        /// Runs one of our scripts as the build on GitHub does.
        fn script(name: &str, words: &[&str], secret: &str) -> bool {
            let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../installer").join(name);
            let output = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(file)
                .args(words)
                .env("GGB_UPDATE_KEY", secret)
                .output()
                .unwrap();
            eprintln!("{name}: {}", String::from_utf8_lossy(&output.stderr));
            output.status.success()
        }

        type Pages = Arc<Mutex<HashMap<String, Vec<u8>>>>;

        /// A web server with these pages, and an updater that asks it.
        fn serve(folder: &Path, key: [u8; 64], ours: Version) -> (Real, Pages) {
            let pages = Pages::default();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let for_server = pages.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let mut first = String::new();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    reader.read_line(&mut first).unwrap();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                            break;
                        }
                        assert!(!line.to_lowercase().starts_with("cookie"), "{line}");
                    }
                    let path = first.split(' ').nth(1).unwrap().to_owned();
                    let page = for_server.lock().unwrap().get(&path).cloned();
                    let (status, page) = page.map_or(("404 Not Found", Vec::new()), |page| ("200 OK", page));
                    let head =
                        format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", page.len());
                    // The other side may have had enough.
                    let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&page));
                }
            });
            let folder = folder.join("update");
            let real =
                Real { host: "127.0.0.1".into(), port, is_secure: false, path: "/releases".into(), key, ours, folder };
            (real, pages)
        }

        #[test]
        fn only_what_we_signed() {
            let folder = std::env::temp_dir().join(format!("ggbrowser-update-{}", std::process::id()));
            fs::create_dir(&folder).unwrap();
            let at = |name: &str| folder.join(name).to_str().unwrap().to_owned();
            let keys: Vec<(String, [u8; 64])> = ["one", "two"]
                .iter()
                .map(|name| {
                    let (secret, public) = (at(&format!("{name}.secret")), at(&format!("{name}.txt")));
                    assert!(script("new-update-key.ps1", &["-Secret", &secret, "-Public", &public], ""));
                    // An existing key must not get lost.
                    assert!(!script("new-update-key.ps1", &["-Secret", &secret, "-Public", &public], ""));
                    let read = |file: &str| fs::read_to_string(file).unwrap().trim().to_owned();
                    (read(&secret), bytes(&read(&public)).unwrap())
                })
                .collect();
            let setup = b"a made-up setup file".repeat(9000);
            fs::write(at("setup.exe"), &setup).unwrap();
            let sign = |version: &str, key: usize, public: &str| {
                let out = at("update.txt");
                let _ = fs::remove_file(&out);
                let (setup, public) = (at("setup.exe"), at(public));
                let words = ["-Setup", &setup, "-Version", version, "-Out", &out, "-Public", &public];
                script("sign-update.ps1", &words, &keys[key].0).then(|| fs::read(&out).unwrap())
            };
            let good = sign("0.2.0", 0, "one.txt").unwrap();
            let foreign = sign("0.2.0", 1, "two.txt").unwrap();
            // The script notices if the secret isn't the one that the app expects.
            assert_eq!(sign("0.2.0", 1, "one.txt"), None);
            let newer = sign("0.10.0", 0, "one.txt").unwrap();

            let (real, pages) = serve(&folder, keys[0].1, Version(0, 2, 0));
            let put = |path: &str, bytes: &[u8]| pages.lock().unwrap().insert(path.into(), bytes.to_vec());
            const TEXT: &str = "/releases/latest/download/update.txt";
            assert!(real.check().unwrap_err().to_string().contains("no release"));
            // The same version, or an older one that was signed once, isn't an update.
            put(TEXT, &good);
            assert_eq!(real.check().unwrap(), None);
            put(TEXT, &newer);
            let new = real.check().unwrap().unwrap();
            assert_eq!((new.version, new.size), (Version(0, 10, 0), setup.len()));

            // Any changed byte, another key, and texts of the wrong kind.
            for at in 0..newer.len() {
                let mut bad = newer.clone();
                bad[at] ^= 1;
                // Hexadecimal digits mean the same in capitals.
                if !bad.eq_ignore_ascii_case(&newer) || at > 128 {
                    assert!(read(&bad, &keys[0].1).is_err(), "byte {at}");
                }
            }
            for bad in [&foreign[..], b"", b"\n", b"x\n", &newer[..100], &newer[..newer.len() - 1], &[b'a'; 5000]] {
                put(TEXT, bad);
                assert!(real.check().is_err());
            }

            const FILE: &str = "/releases/download/v0.10.0/GGBrowser-Setup.exe";
            assert_eq!(real.load(&new).unwrap_err().kind(), io::ErrorKind::NotFound);
            let mut changed = setup.clone();
            changed[5000] ^= 1;
            for bad in [&changed[..], &setup[1..], &[&setup[..], b"more"].concat()] {
                put(FILE, bad);
                assert!(real.load(&new).is_err());
                assert!(!real.folder.exists(), "a bad file got to the disk");
            }
            put(FILE, &setup);
            let (file, hold) = real.load(&new).unwrap();
            assert_eq!(fs::read(&file).unwrap(), setup);
            // Nobody changes it before it runs. That is also so for a second window.
            assert!(fs::write(&file, "x").is_err() && fs::remove_file(&file).is_err());
            assert!(fs::rename(&file, folder.join("moved")).is_err() && real.load(&new).is_err());
            drop(hold);
            put(TEXT, &newer);
            assert!(real.check().unwrap().is_some());
            assert!(!real.folder.exists(), "it wasn't tidied up");
            fs::remove_dir_all(&folder).unwrap();
        }

        #[test]
        fn our_key_is_a_key() {
            let key = bytes(KEY.trim()).unwrap();
            assert!(!is_signed(b"text", &[1; 64], &key).unwrap());
        }

        /// Goes online, so only when wanted.
        #[test]
        #[ignore = "asks GitHub"]
        fn a_real_download() {
            let real = Real {
                host: "github.com".into(),
                port: 443,
                is_secure: true,
                path: "/jrsoftware/issrc/releases".into(),
                key: [0; 64],
                ours: Version(0, 0, 0),
                folder: PathBuf::new(),
            };
            // Leads to another server, as our own files will.
            assert_eq!(&real.get("download/is-7_1_1/innosetup-7.1.1-x64.exe", MOST).unwrap()[..2], b"MZ");
            assert_eq!(real.get("download/nothing/there", MOST).unwrap_err().kind(), io::ErrorKind::NotFound);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        let read = |text| Version::read(text);
        assert!(read("0.10.0") > read("0.9.9") && read("1.0.0") > read("0.99.99"));
        assert_eq!(read("1.2.3").unwrap().to_string(), "1.2.3");
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "v1.2.3", "1.02.3", "1.2.+3", " 1.2.3", "1.2.3-beta"] {
            assert_eq!(read(bad), None, "{bad}");
        }
        assert!(Version::ours() >= Version(0, 1, 0));
    }
}
