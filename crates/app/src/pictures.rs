//! Small pictures and the beginning of texts, made on other threads.
//!
//! On Windows the system makes the pictures, as for Explorer, so there are some for every kind of file that has a
//! program for it.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};

use crate::folder::literal;
use crate::icons::{self, Icon};

/// More would only wait for the same drive.
const THREADS: usize = 2;
/// Pictures to keep. One in the grid takes about 200 KB.
const MOST: usize = 300;
/// Making them known to the graphics card takes time, and no frame may take long.
const NEW_IN_A_FRAME: usize = 6;
/// How much of a text is read.
const TEXT: u64 = 16 << 10;

/// The same file with other content is another one.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Wish {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<i64>,
    /// How large the picture may be, in pixels. No text if it is small.
    pub side: u32,
}

#[derive(Clone)]
pub enum Content {
    /// Nothing that could be shown.
    None,
    Picture(TextureHandle),
    Text(Arc<str>),
}

enum Made {
    None,
    Picture(ColorImage),
    Text(String),
}

#[derive(Default)]
struct State {
    /// The last one comes first.
    wishes: Vec<Wish>,
    /// What the threads are working on.
    current: Vec<Wish>,
    made: Vec<(Wish, Made)>,
    is_closed: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    ready: Box<dyn Fn() + Send + Sync>,
}

pub struct Pictures {
    shared: Arc<Shared>,
    /// With the frame that needed it last.
    kept: HashMap<Wish, (Content, u64)>,
    wishes: Vec<Wish>,
    frame: u64,
    is_running: bool,
}

/// Whether it is worth asking for something to show.
pub fn has_content(name: &str) -> bool {
    matches!(icons::of_file(name), Icon::Picture | Icon::Video | Icon::Document | Icon::Code) || is_text(name)
}

fn is_text(name: &str) -> bool {
    let end = name.rsplit_once('.').map(|(_, end)| end.to_ascii_lowercase()).unwrap_or_default();
    icons::of_file(name) == Icon::Code || matches!(&*end, "txt" | "md" | "csv" | "log" | "" | "gitignore" | "conf")
}

impl Pictures {
    /// `ready` is called on another thread when something was made.
    pub fn new(ready: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Shared { state: State::default().into(), changed: Condvar::new(), ready: Box::new(ready) };
        Self { shared: Arc::new(shared), kept: HashMap::new(), wishes: Vec::new(), frame: 0, is_running: false }
    }

    /// `None` until it is made. Has to be asked for in every frame that needs it.
    pub fn get(&mut self, wish: Wish) -> Option<Content> {
        if let Some((content, used)) = self.kept.get_mut(&wish) {
            *used = self.frame;
            return Some(content.clone());
        }
        self.wishes.push(wish);
        None
    }

    /// Takes what was made, and passes on what this frame still needs. What isn't needed any more isn't made.
    pub fn end_frame(&mut self, ctx: &egui::Context) {
        let mut wishes = std::mem::take(&mut self.wishes);
        // The first ones asked for are at the top of the window.
        wishes.reverse();
        let made: Vec<_> = {
            let mut state = self.shared.lock();
            let count = state.made.len().min(NEW_IN_A_FRAME);
            let made = state.made.drain(..count).collect();
            if !state.made.is_empty() {
                ctx.request_repaint();
            }
            wishes.retain(|wish| !state.current.contains(wish) && !state.made.iter().any(|(made, _)| made == wish));
            if state.wishes != wishes {
                state.wishes = wishes;
                if !state.wishes.is_empty() {
                    if !std::mem::replace(&mut self.is_running, true) {
                        for _ in 0..THREADS {
                            let shared = self.shared.clone();
                            std::thread::spawn(move || shared.work());
                        }
                    }
                    self.shared.changed.notify_all();
                }
            }
            made
        };
        if !made.is_empty() {
            ctx.request_repaint();
        }
        for (wish, made) in made {
            let content = match made {
                Made::None => Content::None,
                Made::Text(text) => Content::Text(text.into()),
                Made::Picture(image) => Content::Picture(ctx.load_texture("thumbnail", image, TextureOptions::LINEAR)),
            };
            self.kept.insert(wish, (content, self.frame));
        }
        if self.kept.len() > MOST {
            let mut used: Vec<_> = self.kept.values().map(|(_, used)| *used).collect();
            used.sort_unstable();
            // Never those of this frame, or they would be made again and again.
            let limit = used[used.len() - MOST].min(self.frame);
            self.kept.retain(|_, (_, used)| *used >= limit);
        }
        self.frame += 1;
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        self.shared.lock().is_closed = true;
        self.shared.changed.notify_all();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("nothing can fail while the pictures are locked")
    }

    fn work(&self) {
        let _system = System::start();
        let mut state = self.lock();
        loop {
            if state.is_closed {
                return;
            }
            let Some(wish) = state.wishes.pop() else {
                state = self.changed.wait(state).expect("nothing can fail while the pictures are locked");
                continue;
            };
            state.current.push(wish.clone());
            drop(state);
            let made = make(&wish);
            state = self.lock();
            state.current.retain(|current| *current != wish);
            state.made.push((wish, made));
            drop(state);
            (self.ready)();
            state = self.lock();
        }
    }
}

fn make(wish: &Wish) -> Made {
    let name = wish.path.file_name().unwrap_or_default().to_string_lossy();
    if is_text(&name) {
        // In a small picture nobody could read it.
        return if wish.side > 300 { text(&wish.path).map_or(Made::None, Made::Text) } else { Made::None };
    }
    picture(&wish.path, wish.side).map_or(Made::None, Made::Picture)
}

/// The beginning, if it is text.
fn text(path: &Path) -> Option<String> {
    if is_elsewhere(path) {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(literal(path)).ok()?.take(TEXT).read_to_end(&mut bytes).ok()?;
    decode(&bytes)
}

fn decode(bytes: &[u8]) -> Option<String> {
    let text = match bytes {
        [0xFF, 0xFE, rest @ ..] => {
            let units: Vec<_> = rest.as_chunks().0.iter().map(|two| u16::from_le_bytes(*two)).collect();
            String::from_utf16_lossy(&units)
        }
        _ if bytes.contains(&0) => return None,
        _ => String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)).into_owned(),
    };
    // Lines longer than the panel only cost time.
    let lines = text.lines().take(80).map(|line| line.chars().take(200).collect::<String>().replace('\t', "    "));
    let text = lines.collect::<Vec<_>>().join("\n");
    (!text.trim().is_empty()).then_some(text)
}

/// Whether reading the file would first get it from the internet.
#[cfg(windows)]
fn is_elsewhere(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    };
    let elsewhere = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;
    std::fs::symlink_metadata(literal(path)).is_ok_and(|data| data.file_attributes() & elsewhere != 0)
}

#[cfg(not(windows))]
fn is_elsewhere(_: &Path) -> bool {
    false
}

/// What a thread needs before it can ask Windows for pictures.
#[cfg(windows)]
struct System(bool);

#[cfg(windows)]
impl System {
    fn start() -> Self {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
        // SAFETY: this thread is ours, and closes it again when this value is dropped.
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok())
    }
}

#[cfg(windows)]
impl Drop for System {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: it was opened on this thread, and nothing of it is left.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

#[cfg(windows)]
fn picture(path: &Path, side: u32) -> io::Result<ColorImage> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
        GetDIBits, GetObjectW,
    };
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_INCACHEONLY,
        SIIGBF_THUMBNAILONLY,
    };
    use windows_core::HSTRING;

    // Windows would take another file for some names.
    if !crate::clipboard::is_plain(path) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut flags = SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK;
    if is_elsewhere(path) {
        flags |= SIIGBF_INCACHEONLY;
    }
    // SAFETY: all pointers are to live locals, and the buffer has the size that the header tells. The picture and the
    // context are ours and are given back.
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        let bitmap = item.GetImage(SIZE { cx: side as i32, cy: side as i32 }, flags)?;
        let mut about = BITMAP::default();
        let known = GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some((&raw mut about).cast()));
        let (width, height) = (about.bmWidth, about.bmHeight.abs());
        let mut result = Err(io::ErrorKind::InvalidData.into());
        if known != 0 && (1..=4096).contains(&width) && (1..=4096).contains(&height) {
            let mut bytes = vec![0u8; width as usize * height as usize * 4];
            let mut header = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    // From the top down.
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let context = CreateCompatibleDC(None);
            let data = Some(bytes.as_mut_ptr().cast());
            let lines = GetDIBits(context, bitmap, 0, height as u32, data, &mut header, DIB_RGB_COLORS);
            let _ = DeleteDC(context);
            if lines == height {
                // Pictures without transparency can come without that part.
                let is_solid = bytes.as_chunks::<4>().0.iter().all(|dot| dot[3] == 0);
                for dot in bytes.as_chunks_mut::<4>().0 {
                    dot.swap(0, 2);
                    if is_solid {
                        dot[3] = 255;
                    }
                }
                let size = [width as usize, height as usize];
                result = Ok(shrink(ColorImage::from_rgba_premultiplied(size, &bytes), side as usize));
            }
        }
        let _ = DeleteObject(bitmap.into());
        result
    }
}

/// Windows may have only a much larger one.
#[cfg(windows)]
fn shrink(image: ColorImage, side: usize) -> ColorImage {
    let [width, height] = image.resolution();
    let step = width.max(height).div_ceil(side.max(1) * 2);
    if step <= 1 {
        return image;
    }
    let size = [(width / step).max(1), (height / step).max(1)];
    let mut bytes = Vec::with_capacity(size[0] * size[1] * 4);
    for y in 0..size[1] {
        for x in 0..size[0] {
            let mut sum = [0u32; 4];
            let mut count = 0;
            for row in (y * step)..((y + 1) * step).min(height) {
                for dot in &image.pixels()[row * width + x * step..row * width + ((x + 1) * step).min(width)] {
                    dot.to_array().into_iter().zip(&mut sum).for_each(|(value, sum)| *sum += u32::from(value));
                    count += 1;
                }
            }
            bytes.extend(sum.map(|sum| (sum / count) as u8));
        }
    }
    ColorImage::from_rgba_premultiplied(size, &bytes)
}

#[cfg(not(windows))]
struct System;

#[cfg(not(windows))]
impl System {
    fn start() -> Self {
        Self
    }
}

#[cfg(not(windows))]
fn picture(path: &Path, side: u32) -> io::Result<ColorImage> {
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    // A small file can claim to be huge.
    (limits.max_image_width, limits.max_image_height) = (Some(16_384), Some(16_384));
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let image = reader.decode().map_err(io::Error::other)?.thumbnail(side, side).into_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Ok(ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        assert_eq!(decode(b"\xEF\xBB\xBFone\r\n\ttwo").unwrap(), "one\n    two");
        assert_eq!(decode(b"\xFF\xFEa\0\xE4\0").unwrap(), "aä");
        assert_eq!(decode("ü".as_bytes().split_at(1).0).unwrap(), "\u{FFFD}");
        for nothing in [&b""[..], b" \n", b"MZ\x90\0\x03"] {
            assert_eq!(decode(nothing), None);
        }
        assert_eq!(decode(&b"x\n".repeat(500)).unwrap().lines().count(), 80);
    }

    /// A red picture with a blue corner at the top left.
    fn bitmap(side: i32) -> Vec<u8> {
        let mut bytes = b"BM".to_vec();
        for value in [54 + side * side * 4, 0, 54, 40, side, -side, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
            bytes.extend(value.to_le_bytes());
        }
        for at in 0..side * side {
            let is_blue = at / side < side / 4 && at % side < side / 4;
            bytes.extend(if is_blue { [255, 0, 0, 255] } else { [0, 0, 255, 255] });
        }
        bytes
    }

    #[test]
    fn made_for_the_window() {
        let folder = std::env::temp_dir().join(format!("ggbrowser-pictures-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let files = [("a.bmp", bitmap(400)), ("b.txt", b"hello".to_vec()), ("broken.png", b"no picture".to_vec())];
        files.iter().for_each(|(name, bytes)| std::fs::write(folder.join(name), bytes).unwrap());
        let wish = |name: &str, side| Wish { path: folder.join(name), size: 1, modified: None, side };
        let ctx = egui::Context::default();
        let (told, news) = std::sync::mpsc::channel();
        let mut pictures = Pictures::new(move || {
            let _ = told.send(());
        });
        let mut wait = |wish: Wish| loop {
            if let Some(content) = pictures.get(wish.clone()) {
                return content;
            }
            pictures.end_frame(&ctx);
            news.recv_timeout(std::time::Duration::from_secs(20)).expect("a picture");
            pictures.end_frame(&ctx);
        };
        assert!(matches!(wait(wish("b.txt", 512)), Content::Text(text) if &*text == "hello"));
        assert!(matches!(wait(wish("b.txt", 256)), Content::None));
        assert!(matches!(wait(wish("broken.png", 256)), Content::None));
        assert!(matches!(wait(wish("gone.png", 256)), Content::None));
        let Content::Picture(picture) = wait(wish("a.bmp", 256)) else { panic!("no picture") };
        let [width, height] = picture.resolution();
        assert!(width == height && (100..=512).contains(&width), "{width} x {height}");
        drop(wait);
        // The right way up, and in the right colours.
        let _system = System::start();
        let image = super::picture(&folder.join("a.bmp"), 256).unwrap();
        let [width, height] = image.resolution();
        let dot = |x: usize, y: usize| image.pixels()[y * width + x].to_array();
        assert!(dot(4, 4)[2] > 200 && dot(4, 4)[0] < 60, "{:?}", dot(4, 4));
        for (x, y) in [(width - 4, 4), (4, height - 4), (width - 4, height - 4)] {
            assert!(dot(x, y)[0] > 200 && dot(x, y)[2] < 60, "{:?}", dot(x, y));
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
