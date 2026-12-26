//! Cleans up after tests that use the real trash.

#[allow(dead_code)]
pub mod files;

use std::fs;
use std::path::{Path, PathBuf};

/// Removes from the trash, for good, only what came from this folder of a test. Also after a test that failed.
pub fn purge_all(folder: &Path) {
    assert!(folder.file_name().unwrap().to_str().unwrap().starts_with("target-"));
    for (note, content) in notes(folder) {
        match fs::symlink_metadata(&content) {
            Ok(data) if data.is_dir() => drop(fs::remove_dir_all(&content)),
            // The second one is for links to folders.
            Ok(_) if fs::remove_file(&content).is_err() => drop(fs::remove_dir(&content)),
            _ => {}
        }
        let _ = fs::remove_file(note);
    }
}

#[cfg(windows)]
fn notes(folder: &Path) -> Vec<(PathBuf, PathBuf)> {
    let start: Vec<u8> = format!(r"{}\", folder.display()).encode_utf16().flat_map(u16::to_le_bytes).collect();
    let bins = folder.ancestors().last().unwrap().join("$RECYCLE.BIN");
    let bins = fs::read_dir(bins).into_iter().flatten().flatten();
    // Those of other people can't be read.
    let all = bins.filter_map(|bin| fs::read_dir(bin.path()).ok()).flatten().flatten().map(|entry| entry.path());
    all.filter_map(|note| {
        let name = note.file_name()?.to_str()?;
        let content = note.with_file_name(format!("$R{}", name.strip_prefix("$I")?));
        // The path starts after 28 bytes with the size, the date and the length.
        fs::read(&note).ok()?.get(28..)?.starts_with(&start).then_some((note, content))
    })
    .collect()
}

#[cfg(not(windows))]
fn notes(folder: &Path) -> Vec<(PathBuf, PathBuf)> {
    let bin = std::env::home_dir().unwrap().join(".local/share/Trash");
    let start = format!("[Trash Info]\nPath={}/", folder.display());
    let all = fs::read_dir(bin.join("info")).into_iter().flatten().flatten().map(|entry| entry.path());
    all.filter_map(|note| {
        let content = bin.join("files").join(note.file_stem()?);
        fs::read_to_string(&note).ok()?.starts_with(&start).then_some((note, content))
    })
    .collect()
}

/// What is in the trash from this folder: old places and content.
#[allow(dead_code)]
pub fn trashed(folder: &Path) -> Vec<String> {
    notes(folder).into_iter().filter_map(|(_, content)| fs::read_to_string(content).ok()).collect()
}
