//! Opens the window.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use ggb_app::search::Source;
#[cfg(windows)]
use ggb_app::shortcut;
use ggb_app::{drives, folder, measure, process, setup, unfinished, updates, window};

const HELP: &str = "ggb-app [--folder FOLDER] [--search TEXT]

For testing:
  --pipe NAME          ask another service than the usual one
  --index FILE         search an index made by `ggb-bench generate` instead
  --measure start      close once the first results are drawn
  --measure use        type and scroll by itself, then close
  --try-setup          show how search is set up, without installing anything
  --try-update         show how an update looks, without going online or installing anything
  --run ACTION         do this first, by its name in the list of actions; can be repeated
  --picture FILE.bmp   save what the window looks like, then close";

/// Without it, everything works but dragging to and from other programs, and being called by the shortcut.
#[cfg(windows)]
fn connect(window: &mut window::Window, creation: &eframe::CreationContext) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(RawWindowHandle::Win32(handle)) = creation.window_handle().map(|handle| handle.as_raw()) else { return };
    let (send, called) = std::sync::mpsc::channel();
    let ctx = creation.egui_ctx.clone();
    shortcut::listen(handle.hwnd.get() as *mut _, move || {
        let _ = send.send(());
        ctx.request_repaint();
    });
    window.take_calls(called);
    if let Ok(system) =
        ggb_app::drag::System::new(handle.hwnd.get() as *mut _, window.desk(), creation.egui_ctx.clone())
    {
        window.connect(Box::new(system));
    }
}

/// For the title bar and the taskbar.
fn icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png")).expect("our own picture")
}

fn main() -> ExitCode {
    let mut options = window::Options::default();
    let mut args = std::env::args().skip(1);
    // The copy without a window, see `shortcut`.
    #[cfg(windows)]
    if let ("--wait", Some(keys)) = (std::env::args().nth(1).as_deref().unwrap_or_default(), std::env::args().nth(2)) {
        let done = shortcut::Keys::read(&keys).ok_or("unknown keys".to_owned()).and_then(shortcut::wait);
        return if done.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    while let Some(arg) = args.next() {
        if arg == "--try-setup" {
            let trial = Arc::new(setup::StandIn::new(drives::names(), Duration::from_secs(4)));
            options.setup = Some(trial.clone());
            options.trial = Some(trial);
            continue;
        }
        if arg == "--try-update" {
            let mut trial = updates::StandIn::new(updates::Version(9, 0, 0), Duration::from_secs(2));
            trial.package = cfg!(target_os = "linux").then_some(updates::Package::Deb);
            options.updates = Some(Arc::new(trial));
            continue;
        }
        let value = args.next();
        match (arg.as_str(), value) {
            ("--index", Some(value)) => options.source = Some(Source::File(value.into())),
            ("--pipe", Some(value)) => {
                let pipe = if cfg!(windows) { format!(r"\\.\pipe\{value}") } else { value };
                options.source = Some(Source::Service(pipe));
            }
            ("--folder", Some(value)) => options.folder = folder::typed(&value),
            ("--search", Some(value)) => options.search = value,
            ("--measure", Some(value)) if value == "start" => options.measure = Some(measure::Kind::Start),
            ("--measure", Some(value)) if value == "use" => options.measure = Some(measure::Kind::Use),
            ("--run", Some(value)) => options.run.push(value),
            ("--picture", Some(value)) => options.picture = Some(PathBuf::from(value)),
            _ => {
                eprintln!("{HELP}");
                return ExitCode::FAILURE;
            }
        }
    }
    // Not while testing with something else than the usual service.
    if options.setup.is_none() && options.source.is_none() && options.measure.is_none() && options.picture.is_none() {
        #[cfg(windows)]
        {
            options.setup = Some(Arc::new(setup::Real));
        }
        #[cfg(any(windows, target_os = "linux"))]
        if options.updates.is_none() {
            options.updates = updates::Real::new().map(|real| Arc::new(real) as _);
        }
        #[cfg(windows)]
        {
            options.shortcut = shortcut::System::new().ok().map(|system| Arc::new(system) as _);
        }
    }
    // Shows as turned off then, because nobody has turned on one with this name.
    #[cfg(windows)]
    if let (Some(_), Ok(program)) = (&options.picture, std::env::current_exe()) {
        options.shortcut = Some(Arc::new(shortcut::System::named("GGBrowser picture", program)));
    }
    process::no_disk_dialogs();
    #[cfg(windows)]
    {
        options.clipboard = Some(std::rc::Rc::new(ggb_app::clipboard::System));
    }
    options.settings = unfinished::folder().map(|folder| folder.join("settings.txt"));
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 780.0])
            .with_min_inner_size([420.0, 240.0])
            .with_icon(icon())
            // Linux finds our name and icon by the file with this name.
            .with_app_id("io.github.MitchTravis0.GGBrowser")
            // Ours also says where the files are, and never lets the other program delete them.
            .with_drag_and_drop(cfg!(not(windows))),
        clipboard_shortcuts: cfg!(not(windows)),
        ..Default::default()
    };
    let result = eframe::run_native(
        "GGBrowser",
        native,
        Box::new(|creation| {
            #[cfg_attr(not(windows), expect(unused_mut))]
            let mut window = window::Window::new(options, &creation.egui_ctx);
            #[cfg(windows)]
            connect(&mut window, creation);
            Ok(Box::new(window))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("can't open the window: {error}");
            ExitCode::FAILURE
        }
    }
}
