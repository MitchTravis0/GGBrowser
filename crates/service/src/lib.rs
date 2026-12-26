//! Keeps the index and answers searches from programs on this computer.
//!
//! It may read more than the people who ask, so it must never tell anyone about a file that they
//! could not find by browsing. Only `session` searches, and only with `search_visible`.

pub mod protocol;

#[cfg(windows)]
pub mod access;
#[cfg(windows)]
pub mod client;
#[cfg(windows)]
mod drive;
#[cfg(windows)]
pub mod host;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod places;
#[cfg(windows)]
mod rules;
#[cfg(windows)]
mod server;
#[cfg(windows)]
mod session;
#[cfg(windows)]
pub mod setup;

#[cfg(windows)]
pub use server::{Service, Settings};
