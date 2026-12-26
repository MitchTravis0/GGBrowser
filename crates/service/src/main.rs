//! The service as an ordinary program, and a small client to try it with.

const HELP: &str = "ggb-service

  run --data FOLDER [--pipe NAME] DRIVE...   index the drives and answer searches until Ctrl+C
                                             (needs administrator rights)
  search [--pipe NAME] [--own] TEXT...       ask a running service, as whoever runs this
  status [--pipe NAME] [--own]               say which drives are ready
  install | remove                           set it up as a Windows service, or undo that
                                             (needs administrator rights)
  service                                    only for Windows itself

With --own, a service that this account runs without administrator rights is trusted too.
";

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match windows::run(std::env::args().skip(1).collect()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("{HELP}\nIt only works on Windows so far.");
}

#[cfg(windows)]
mod windows {
    use std::error::Error;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use ggb_platform::scan_table;
    use ggb_service::client::{Client, RunBy};
    use ggb_service::protocol::{Reply, Request};
    use ggb_service::{Service, Settings, host, setup};
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

    static STOP: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn on_stop(_: u32) -> i32 {
        STOP.store(true, Ordering::Relaxed);
        1
    }

    fn finish(result: Result<(), setup::Problem>) -> ! {
        match &result {
            Ok(()) => println!("done"),
            Err(problem) => eprintln!("{problem}"),
        }
        std::process::exit(setup::exit_code(result))
    }

    pub fn run(mut words: Vec<String>) -> Result<(), Box<dyn Error>> {
        let mut take = |option: &str| {
            let at = words.iter().position(|word| word == option)?;
            words.remove(at);
            (at < words.len()).then(|| words.remove(at))
        };
        let pipe = take("--pipe").unwrap_or("ggbrowser".into());
        let pipe = format!(r"\\.\pipe\{pipe}");
        let data = take("--data");
        let own = words.iter().position(|word| word == "--own").map(|at| words.remove(at)).is_some();
        let run_by = if own { RunBy::AlsoThisAccount } else { RunBy::Administrator };
        if words.is_empty() {
            return Err(super::HELP.into());
        }
        match (words.remove(0).as_str(), data) {
            ("service", None) if words.is_empty() => Ok(host::run()?),
            // The app reads the exit code, and a person the text.
            ("install", None) if words.is_empty() => finish(setup::install()),
            ("remove", None) if words.is_empty() => finish(setup::remove()),
            ("remove", None) if words == ["--ask"] => {
                setup::ask_and_remove();
                Ok(())
            }
            ("run", Some(data)) if !words.is_empty() => {
                let mut drives: Vec<(String, Box<dyn Fn() -> ggb_platform::Scan + Send>)> = Vec::new();
                for word in &words {
                    let letter = word.trim_end_matches(['\\', ':']).to_ascii_uppercase();
                    if letter.len() != 1 || !letter.as_bytes()[0].is_ascii_uppercase() {
                        return Err(format!("not a drive: {word}").into());
                    }
                    let name = format!("{letter}:");
                    if !drives.iter().any(|(other, _)| *other == name) {
                        drives.push((name, Box::new(scan_table)));
                    }
                }
                // SAFETY: the handler only sets a flag.
                unsafe { SetConsoleCtrlHandler(Some(on_stop), 1) };
                let log = Box::new(|line: &str| println!("{line}"));
                let service = Service::start(Settings { pipe, data: data.into(), drives, make_journal: None, log })?;
                while !STOP.load(Ordering::Relaxed) {
                    if service.is_broken() {
                        return Err("a part of the service broke down".into());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Ok(())
            }
            ("search", None) => {
                let text = words.join(" ");
                match Client::connect(&pipe, run_by)?.ask(&Request::Search {
                    text,
                    limit: 20,
                    order: Default::default(),
                })? {
                    Reply::Results(results) => {
                        println!("{} matches, {} drives not ready", results.total, results.missing_drives);
                        for item in results.items {
                            println!("{}", String::from_utf8_lossy(&item.path));
                        }
                        Ok(())
                    }
                    Reply::Refused(why) => Err(why.into()),
                    Reply::Status(_) => Err("the service gave a strange answer".into()),
                }
            }
            ("status", None) => {
                if let Reply::Status(drives) = Client::connect(&pipe, run_by)?.ask(&Request::Status)? {
                    drives.iter().for_each(|drive| println!("{} {:?}", drive.name, drive.state));
                }
                Ok(())
            }
            _ => Err(super::HELP.into()),
        }
    }
}
