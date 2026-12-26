//! Folders with random permissions, and limited users to look at them.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ggb_service::access::{Rule, Sid, User};

use crate::rng::Rng;

/// Users, authenticated users, everyone, people at this PC.
pub const GROUPS: [&str; 4] = ["BU", "AU", "WD", "IU"];

/// This account always comes first with full access, so that the test can read and remove the
/// folder. The limited users have this account taken away, so only the rest applies to them.
pub fn random_rule(rng: &mut Rng, me: &str) -> (String, bool) {
    let mut text = format!("D:P(A;OICI;FA;;;{me})");
    for _ in 0..rng.below(4) {
        let kind = if rng.one_in(3) { "D" } else { "A" };
        let reach = rng.pick(&["OICI", "OICI", "CI", "", "OICIIO", "CINP"]);
        // Everything, read, list only, list and wait, enter only, write, read permissions only.
        let rights = rng.pick(&["FA", "FR", "GR", "0x1", "0x100001", "0x100020", "FW", "RC"]);
        text += &format!("({kind};{reach};{rights};;;{})", rng.pick(&GROUPS));
    }
    let label = rng.one_in(8);
    if label {
        // Programs with a lower trust level may not read.
        text += "S:(ML;OICI;NRNW;;;ME)";
    }
    (text, label)
}

pub fn make(folder: &Path, depth: usize, rng: &mut Rng, me: &str, count: &mut usize) {
    // The rest inherit from the folder above.
    if depth == 0 || rng.one_in(3) {
        let (text, label) = random_rule(rng, me);
        Rule::parse(&text).unwrap().apply(folder, label).unwrap();
    }
    for i in 0..1 + rng.below(3) {
        fs::write(folder.join(format!("file{i}")), "").unwrap();
    }
    if depth < 6 {
        for i in 0..1 + rng.below(3) {
            let inner = folder.join(format!("folder{i}"));
            fs::create_dir(&inner).unwrap();
            *count += 1;
            make(&inner, depth + 1, rng, me, count);
        }
    }
}

/// Everything found by listing folders from the top.
pub fn browse(folder: &Path, found: &mut BTreeSet<PathBuf>) {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) => {
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
            return;
        }
    };
    for entry in entries {
        let entry = entry.unwrap();
        found.insert(entry.path());
        if entry.file_type().unwrap().is_dir() {
            browse(&entry.path(), found);
        }
    }
}

/// The SID of the account running the test.
pub fn me() -> String {
    let output = std::process::Command::new("whoami").args(["/user", "/fo", "csv", "/nh"]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.trim().rsplit(',').next().unwrap().trim_matches('"').to_owned()
}

/// This account and limited versions of it, with names for messages.
pub fn users(me: &str) -> io::Result<Vec<(String, User)>> {
    let my_sid = Sid::parse(me)?;
    let groups = GROUPS.map(|group| Sid::parse(group).expect("these always exist"));
    let mut users = vec![("this account".to_owned(), User::current()?)];
    for mask in 0..16 {
        let mut without = vec![&my_sid];
        without.extend(groups.iter().enumerate().filter(|(i, _)| mask >> i & 1 != 0).map(|(_, sid)| sid));
        users.push((format!("without {mask:04b}"), User::limited(&without, &[], false)?));
    }
    users.push(("sandbox".into(), User::limited(&[&my_sid], &[], true)?));
    users.push(("only everyone".into(), User::limited(&[&my_sid], &[&groups[2]], false)?));
    Ok(users)
}
