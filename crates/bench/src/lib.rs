//! Tools for checking and measuring `ggb-core` with made-up file names.

#[cfg(windows)]
pub mod ask;
pub mod drive;
#[cfg(windows)]
pub mod folder_rules;
#[cfg(windows)]
pub mod follow;
pub mod generate;
#[cfg(windows)]
pub mod limited;
pub mod memory;
pub mod queries;
pub mod reference;
pub mod rng;
#[cfg(windows)]
pub mod serve;
