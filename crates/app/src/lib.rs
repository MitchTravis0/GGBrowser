//! The window. It asks the service, and knows nothing about drives itself.

pub mod actions;
pub mod archive;
pub mod clipboard;
pub mod copy;
#[cfg(not(windows))]
mod copy_linux;
#[cfg(windows)]
mod copy_windows;
pub mod desktop;
pub mod destroy;
pub mod drag;
pub mod drives;
pub mod extracting;
pub mod folder;
mod icons;
pub mod inside;
pub mod jobs;
pub mod measure;
pub mod open;

pub mod pack;
pub mod packing;
pub mod picker;
mod pictures;
#[cfg(not(windows))]
mod portal;
pub mod process;
pub mod question;
pub mod rename;
pub mod renames;
pub mod renaming;
#[cfg(windows)]
mod rights;
pub mod search;
pub mod selection;
pub mod settings;
pub mod setup;
pub mod shortcut;
pub mod space;
mod sums;
mod text;
mod theme;
pub mod trash;
pub mod twins;
pub mod unfinished;
pub mod updates;
pub mod window;
mod zipping;
