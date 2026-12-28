//! Keeps the index and answers searches from programs on this computer.
//!
//! It may read more than the people who ask, so it must never tell anyone about a file that they
//! could not find by browsing. Only `session` searches and adds up, and only what is `Visible`.

#[cfg_attr(windows, path = "windows/access.rs")]
#[cfg_attr(target_os = "linux", path = "linux/access.rs")]
pub mod access;
pub mod client;
mod drive;
#[cfg(windows)]
#[path = "windows/host.rs"]
pub mod host;
mod pages;
#[cfg_attr(windows, path = "windows/pipe.rs")]
#[cfg_attr(target_os = "linux", path = "linux/pipe.rs")]
mod pipe;
mod places;
pub mod protocol;
#[cfg_attr(windows, path = "windows/rules.rs")]
#[cfg_attr(target_os = "linux", path = "linux/rules.rs")]
mod rules;
mod server;
mod session;
#[cfg(windows)]
#[path = "windows/setup.rs"]
pub mod setup;

pub use server::{Service, Settings};

/// Where the app finds the service.
pub const PIPE: &str = if cfg!(windows) { r"\\.\pipe\ggbrowser" } else { "/run/ggbrowser/socket" };
