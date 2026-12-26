//! Files that are dragged: which folder is under the pointer, whether they would be copied or moved, and how other
//! programs take part in it.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use eframe::egui::{Pos2, Rect};

/// What the user wants with the keys held down: a copy with Ctrl, a move with Shift.
pub fn wish(ctrl: bool, shift: bool) -> Option<bool> {
    (ctrl != shift).then_some(shift)
}

/// The same path for the same folder, whatever its capitals.
fn plain(path: &Path) -> PathBuf {
    if cfg!(windows) { path.to_string_lossy().to_lowercase().into() } else { path.into() }
}

/// What is dragged, prepared so that each step of the mouse is quick also with very many files.
pub struct Load {
    paths: HashSet<PathBuf>,
    folders: HashSet<PathBuf>,
    /// The drives they are on.
    on: HashSet<PathBuf>,
    drives: Vec<PathBuf>,
}

impl Load {
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a Path>, drives: &[PathBuf]) -> Self {
        let drives = drives.iter().map(|drive| plain(drive)).collect();
        let paths: HashSet<_> = paths.into_iter().map(plain).collect();
        let folders: HashSet<_> = paths.iter().filter_map(|path| path.parent().map(Path::to_owned)).collect();
        let mut load = Self { on: HashSet::new(), paths, folders, drives };
        load.on = load.folders.iter().map(|folder| load.drive(folder)).collect();
        load
    }

    fn drive(&self, path: &Path) -> PathBuf {
        let drives = self.drives.iter().filter(|drive| path.starts_with(drive));
        let start = || path.components().next().map(|start| PathBuf::from(start.as_os_str()));
        drives.max_by_key(|drive| drive.as_os_str().len()).cloned().or_else(start).unwrap_or_default()
    }

    /// Whether dropping it into this folder moves (`true`) or copies it. Nothing if that makes no sense, or the other
    /// program doesn't allow it. Like Explorer: a move on the same drive, and a copy to another one.
    pub fn drop_into(&self, folder: &Path, wish: Option<bool>, can_copy: bool, can_move: bool) -> Option<bool> {
        let folder = plain(folder);
        if self.paths.is_empty() || folder.ancestors().any(|above| self.paths.contains(above)) {
            return None;
        }
        let drive = self.drive(&folder);
        let is_move = match wish {
            Some(is_move) => is_move,
            None if can_copy && can_move => self.on.iter().all(|on| *on == drive),
            None => can_move,
        };
        let is_there = self.folders.iter().all(|from| *from == folder);
        ((if is_move { can_move } else { can_copy }) && !(is_move && is_there)).then_some(is_move)
    }
}

/// A place on the screen where files can be dropped, and the folder that they go to.
#[derive(Clone, PartialEq, Debug)]
pub struct Target {
    pub place: Rect,
    pub into: PathBuf,
}

/// Files of another program over the window.
#[derive(Clone, PartialEq, Debug)]
pub struct Over {
    pub at: Pos2,
    pub count: usize,
    /// Where they would go, and whether that moves them.
    pub into: Option<(Target, bool)>,
}

/// Files that another program dropped.
#[derive(Clone, PartialEq, Debug)]
pub struct Dropped {
    pub paths: Vec<PathBuf>,
    pub into: PathBuf,
    pub is_move: bool,
}

/// The pointer came back into the window with our own files.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Back {
    pub at: Pos2,
    pub ctrl: bool,
    pub shift: bool,
    /// Whether the button is still down.
    pub is_down: bool,
}

/// What the window and the system tell each other.
pub struct Desk {
    /// As they were drawn last. A later one lies on top.
    pub targets: Vec<Target>,
    pub drives: Vec<PathBuf>,
    /// Whether the window can take files now.
    pub is_open: bool,
    /// The inside of the window, and how many pixels a point has.
    pub space: Rect,
    pub scale: f32,
    pub over: Option<Over>,
    pub dropped: Option<Dropped>,
    /// Our own files are on their way through other programs.
    pub is_out: bool,
    pub back: Option<Back>,
}

impl Default for Desk {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            drives: Vec::new(),
            is_open: false,
            space: Rect::NOTHING,
            scale: 1.0,
            over: None,
            dropped: None,
            is_out: false,
            back: None,
        }
    }
}

impl Desk {
    pub fn target(&self, at: Pos2) -> Option<&Target> {
        self.targets.iter().rev().find(|target| target.place.contains(at)).filter(|_| self.is_open)
    }
}

/// How dragging to other programs ended.
pub enum Ended {
    /// The files are over our own window again.
    Back(Back),
    /// Dropped somewhere, or given up.
    Done(io::Result<()>),
}

/// The other programs.
pub trait Outside {
    /// Lets the user drag files to other programs, until the button is let go or the pointer comes back.
    fn drag(&self, paths: &[PathBuf]) -> Ended;
}

#[cfg(windows)]
pub use imp::{System, files, receiver};

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::mem::ManuallyDrop;
    use std::rc::Rc;

    use eframe::egui::{self, pos2};
    use windows::Win32::Foundation::{
        DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HGLOBAL, HWND, POINTL, S_OK,
    };
    use windows::Win32::System::Com::{
        DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
    };
    use windows::Win32::System::Ole::{
        DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, DoDragDrop, IDropSource,
        IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium,
        RevokeDragDrop,
    };
    use windows::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS};
    use windows::Win32::UI::Shell::SHCreateDataObject;
    use windows_core::{BOOL, HRESULT, Ref, Result, implement};
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
    use windows_sys::Win32::System::Ole::CF_HDROP;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};

    use super::*;
    use crate::clipboard::{list_of, names_in};

    type Shared = Rc<RefCell<Desk>>;

    fn format() -> FORMATETC {
        FORMATETC {
            cfFormat: CF_HDROP,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        }
    }

    /// The files as other programs take them. Without looking at the drive, which may be asleep.
    pub fn files(paths: &[PathBuf]) -> Result<IDataObject> {
        let list = list_of(paths);
        // SAFETY: the memory is as large as the list. It belongs to the data object once that has taken it. If it
        // doesn't, the little memory is lost, and nothing else.
        unsafe {
            let data: IDataObject = SHCreateDataObject(None, None, None)?;
            let memory = GlobalAlloc(GMEM_MOVEABLE, list.len());
            let start = if memory.is_null() { std::ptr::null_mut() } else { GlobalLock(memory).cast::<u8>() };
            if start.is_null() {
                return Err(windows_core::Error::from_thread());
            }
            start.copy_from_nonoverlapping(list.as_ptr(), list.len());
            GlobalUnlock(memory);
            let medium = STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: HGLOBAL(memory) },
                pUnkForRelease: ManuallyDrop::new(None),
            };
            data.SetData(&format(), &medium, true)?;
            Ok(data)
        }
    }

    fn paths(data: &IDataObject) -> Option<Vec<PathBuf>> {
        // SAFETY: the memory is ours until it is released, and its size comes from Windows.
        unsafe {
            let mut medium = data.GetData(&format()).ok()?;
            let memory = medium.u.hGlobal.0;
            let start =
                if medium.tymed == TYMED_HGLOBAL.0 as u32 { GlobalLock(memory).cast::<u8>() } else { return None };
            let list = (!start.is_null()).then(|| {
                let list = std::slice::from_raw_parts(start, GlobalSize(memory)).to_vec();
                GlobalUnlock(memory);
                list
            });
            ReleaseStgMedium(&mut medium);
            names_in(&list?).filter(|paths| !paths.is_empty())
        }
    }

    /// Takes the files that other programs drop.
    #[implement(IDropTarget)]
    struct Receiver {
        window: HWND,
        desk: Shared,
        ctx: egui::Context,
        held: RefCell<Option<(Vec<PathBuf>, Load)>>,
    }

    /// Made here, so that it can be tried without a real mouse.
    pub fn receiver(window: *mut core::ffi::c_void, desk: Shared, ctx: egui::Context) -> IDropTarget {
        Receiver { window: HWND(window), desk, ctx, held: RefCell::new(None) }.into()
    }

    impl Receiver_Impl {
        /// Where the files are, and what would happen to them there.
        fn step(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) {
            let mut point = POINT { x: at.x, y: at.y };
            // SAFETY: the window exists as long as it takes files.
            unsafe { ScreenToClient(self.window.0, &mut point) };
            let mut desk = self.desk.borrow_mut();
            let at = pos2(point.x as f32, point.y as f32) / desk.scale;
            let has = |key: MODIFIERKEYS_FLAGS| keys.0 & key.0 != 0;
            // SAFETY: the caller gives a number to read and write.
            let allowed = unsafe { *effect };
            let mut answer = DROPEFFECT_NONE;
            if desk.is_out {
                if desk.space.contains(at) {
                    let (ctrl, shift) = (has(MK_CONTROL), has(MK_SHIFT));
                    desk.back = Some(Back { at, ctrl, shift, is_down: true });
                }
            } else if let Some((paths, load)) = &*self.held.borrow() {
                let can = |one: DROPEFFECT| allowed.0 & one.0 != 0;
                let wish = wish(has(MK_CONTROL), has(MK_SHIFT));
                // With the right button, people expect a menu, which there isn't.
                let target = desk.target(at).filter(|_| !has(MK_RBUTTON)).cloned();
                let into = target.and_then(|target| {
                    let is_move = load.drop_into(&target.into, wish, can(DROPEFFECT_COPY), can(DROPEFFECT_MOVE))?;
                    Some((target, is_move))
                });
                answer = match into {
                    Some((_, true)) => DROPEFFECT_MOVE,
                    Some((_, false)) => DROPEFFECT_COPY,
                    None => DROPEFFECT_NONE,
                };
                desk.over = Some(Over { at, count: paths.len(), into });
            }
            // SAFETY: as above.
            unsafe { *effect = answer };
            drop(desk);
            self.ctx.request_repaint();
        }
    }

    impl IDropTarget_Impl for Receiver_Impl {
        fn DragEnter(
            &self,
            data: Ref<IDataObject>,
            keys: MODIFIERKEYS_FLAGS,
            at: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> Result<()> {
            let found = if self.desk.borrow().is_out { None } else { data.as_ref().and_then(paths) };
            *self.held.borrow_mut() = found.map(|paths| {
                let load = Load::new(paths.iter().map(|path| &**path), &self.desk.borrow().drives);
                (paths, load)
            });
            self.step(keys, at, effect);
            Ok(())
        }

        fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
            self.step(keys, at, effect);
            Ok(())
        }

        fn DragLeave(&self) -> Result<()> {
            *self.held.borrow_mut() = None;
            self.desk.borrow_mut().over = None;
            self.ctx.request_repaint();
            Ok(())
        }

        fn Drop(
            &self,
            _: Ref<IDataObject>,
            keys: MODIFIERKEYS_FLAGS,
            at: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> Result<()> {
            self.step(keys, at, effect);
            let mut desk = self.desk.borrow_mut();
            let into = desk.over.take().and_then(|over| over.into);
            if let Some(((target, is_move), (paths, _))) = into.zip(self.held.take()) {
                if is_move {
                    // We move them ourselves. Told of a move, the other program would delete its files, maybe before
                    // we have them.
                    // SAFETY: the caller gives a number to write.
                    unsafe { *effect = DROPEFFECT_NONE };
                }
                desk.dropped = Some(Dropped { paths, into: target.into, is_move });
            }
            Ok(())
        }
    }

    /// Says when dragging our files ends.
    #[implement(IDropSource)]
    struct Source {
        desk: Shared,
    }

    impl IDropSource_Impl for Source_Impl {
        fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
            if escape.as_bool() || self.desk.borrow().back.is_some() || keys.0 & MK_RBUTTON.0 != 0 {
                DRAGDROP_S_CANCEL
            } else if keys.0 & MK_LBUTTON.0 == 0 {
                DRAGDROP_S_DROP
            } else {
                S_OK
            }
        }

        fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    /// Explorer and the other programs of Windows.
    pub struct System {
        window: HWND,
        desk: Shared,
    }

    impl System {
        /// Has to be called on the thread of the window, which must not take files in another way.
        pub fn new(window: *mut core::ffi::c_void, desk: Shared, ctx: egui::Context) -> Result<Self> {
            let receiver = receiver(window, desk.clone(), ctx);
            // SAFETY: the window belongs to this thread. Windows keeps the receiver as long as it needs it.
            unsafe {
                OleInitialize(None)?;
                RegisterDragDrop(HWND(window), &receiver)?;
            }
            Ok(Self { window: HWND(window), desk })
        }
    }

    impl Drop for System {
        fn drop(&mut self) {
            // SAFETY: only fails if the window is gone already.
            let _ = unsafe { RevokeDragDrop(self.window) };
        }
    }

    /// Right now, not when the last message was read.
    fn is_button_down() -> bool {
        // SAFETY: take only numbers.
        unsafe {
            let button = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON };
            GetAsyncKeyState(button.into()) < 0
        }
    }

    impl Outside for System {
        fn drag(&self, paths: &[PathBuf]) -> Ended {
            // It would be dropped at once, wherever the pointer is by now.
            if !is_button_down() {
                return Ended::Done(Ok(()));
            }
            let result = files(paths).and_then(|data| {
                {
                    let mut desk = self.desk.borrow_mut();
                    (desk.is_out, desk.back) = (true, None);
                }
                let source: IDropSource = Source { desk: self.desk.clone() }.into();
                let allowed = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
                let mut effect = DROPEFFECT_NONE;
                // SAFETY: both objects live until it returns, and nothing of the desk is borrowed meanwhile.
                // The effect isn't looked at: even if it is a move, only the other program may remove the files, because
                // we can't know whether it really has them.
                unsafe { DoDragDrop(&data, &source, allowed, &mut effect) }.ok()
            });
            let mut desk = self.desk.borrow_mut();
            desk.is_out = false;
            match desk.back.take() {
                Some(back) => Ended::Back(Back { is_down: is_button_down(), ..back }),
                None => Ended::Done(result.map_err(io::Error::from)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_or_moves() {
        let (a, b) = if cfg!(windows) { (r"C:\", r"D:\") } else { ("/", "/mnt/b") };
        let drives = [PathBuf::from(a), b.into()];
        let on = |drive: &str, path: &str| path.split('/').fold(PathBuf::from(drive), |path, part| path.join(part));
        let paths = [on(a, "x/one"), on(a, "x/two")];
        let load = Load::new(paths.iter().map(|path| &**path), &drives);
        let into = |folder: PathBuf, wish| load.drop_into(&folder, wish, true, true);
        // The same drive, another one, and the keys.
        assert_eq!(into(on(a, "y"), None), Some(true));
        assert_eq!(into(b.into(), None), Some(false));
        assert_eq!(into(on(b, "y"), Some(true)), Some(true));
        assert_eq!(into(on(a, "y"), Some(false)), Some(false));
        assert_eq!((wish(true, false), wish(false, true), wish(true, true)), (Some(false), Some(true), None));
        // Where they are already, and into themselves.
        assert_eq!(into(on(a, "x"), None), None);
        assert_eq!(into(on(a, "x"), Some(false)), Some(false));
        assert_eq!(into(on(a, "x/one"), None), None);
        assert_eq!(into(on(a, "x/two/deep"), Some(false)), None);
        assert_eq!(into(on(a, "x/one more"), None), Some(true));
        if cfg!(windows) {
            assert_eq!(into(on(a, "X"), None), None);
            assert_eq!(into(on(a, "X/ONE/z"), None), None);
        }
        // What the other program doesn't allow.
        let y = on(a, "y");
        assert_eq!(load.drop_into(&y, None, true, false), Some(false));
        assert_eq!(load.drop_into(&y, Some(true), true, false), None);
        assert_eq!(load.drop_into(&y, None, false, false), None);
        // From two folders, one of which is this one.
        let mixed = [on(a, "x/one"), on(a, "y/two")];
        assert_eq!(Load::new(mixed.iter().map(|path| &**path), &drives).drop_into(&y, None, true, true), Some(true));
        assert_eq!(Load::new([], &drives).drop_into(&y, None, true, true), None);
    }
}
