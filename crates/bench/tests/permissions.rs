//! Puts random permissions on temporary folders, predicts what several limited users can see, and
//! compares that with what Windows lets each of them list.
#![cfg(windows)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use ggb_bench::folder_rules::FolderRules;
use ggb_bench::limited::{browse, make, me, random_rule, users};
use ggb_bench::rng::Rng;
use ggb_core::IndexBuilder;
use ggb_platform::{Scanner, Walker};
use ggb_service::access::{Rule, User, read_only_open_rules};

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let result = fs::remove_dir_all(&self.0);
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

#[test]
fn predicts_what_windows_lets_each_user_list() {
    // With these, administrators can list more than the permissions say. On GitHub they are on from the start.
    read_only_open_rules().unwrap();
    let me = me();
    let users = users(&me).unwrap();

    let (mut checks, mut seen, mut hidden) = (0, 0, 0);
    for seed in 0..12 {
        let temp = Temp::new(&format!("permissions-{seed}"));
        let mut folders = 1;
        make(&temp.0, 0, &mut Rng::new(seed), &me, &mut folders);

        let mut builder = IndexBuilder::default();
        let report = Walker::default().scan(&temp.0, &mut builder, &AtomicBool::new(false)).unwrap();
        assert!(report.denied.is_empty() && report.failed.is_empty());
        let (index, _) = builder.finish().unwrap();
        let path = |id| PathBuf::from(format!(r"\\?\{}", String::from_utf8(index.path(id, b'\\')).unwrap()));

        // Each different rule is stored once, with only a number per folder.
        let saved = temp.0.join("rules");
        let by_folder = FolderRules::from_folders(&index);
        by_folder.save(&saved).unwrap();
        let loaded = FolderRules::load(&saved).unwrap();
        assert_eq!((loaded.folders(), loaded.different()), (by_folder.folders(), by_folder.different()));
        // The way it works with numbers from NTFS, which here come from the first way.
        let by_number = FolderRules::from_numbers(&index, by_folder.numbers().to_vec());
        assert_eq!((by_number.disagreements, by_number.different()), (0, by_folder.different()));
        // Any folder can lack a number, and then Windows is asked about it directly.
        let some = by_folder.numbers().iter().copied().filter(|(id, _)| id % 5 != 0).collect();
        let mut gaps = FolderRules::from_numbers(&index, some);
        assert!(!gaps.open_to(&users[0].1, &index).unwrap()[0], "a folder without a number must be closed");
        assert!(gaps.add_missing(&index) > 1);
        // One number for folders that differ must hide them all, never guess.
        let mixed = FolderRules::from_numbers(&index, by_folder.numbers().iter().map(|&(id, _)| (id, 7)).collect());
        assert_eq!((mixed.disagreements, mixed.unknown()), (1, 1));
        assert_eq!(mixed.visible_to(&users[0].1, &index).unwrap().count(), 1);
        fs::remove_file(&saved).unwrap();

        for (name, user) in &users {
            let open = loaded.open_to(user, &index).unwrap();
            assert_eq!(by_number.open_to(user, &index).unwrap(), open);
            assert_eq!(gaps.open_to(user, &index).unwrap(), open);
            // The folders above the temporary one are closed to most of these users, and not part of the test.
            let visible = index.visible(|id| !path(id).starts_with(&temp.0) || open[id as usize]);
            let predicted: BTreeSet<_> = (0..index.len() as u32)
                .filter(|&id| visible.contains(id))
                .map(path)
                .filter(|path| path != &temp.0 && path.starts_with(&temp.0))
                .collect();
            let actual = user
                .run(|| {
                    let mut found = BTreeSet::new();
                    browse(&temp.0, &mut found);
                    found
                })
                .unwrap();
            let leaked: Vec<_> = predicted.difference(&actual).take(2).collect();
            assert!(leaked.is_empty(), "seed {seed}, {name}: shown but closed: {leaked:?}");
            let missing: Vec<_> = actual.difference(&predicted).take(2).collect();
            assert!(missing.is_empty(), "seed {seed}, {name}: open but not shown: {missing:?}");
            checks += 1;
            seen += actual.len();
            hidden += report.files + report.folders - actual.len();
        }
    }
    println!("{checks} comparisons, {seen} names shown, {hidden} hidden, all as predicted");
    // Otherwise the test would prove little.
    assert!(seen > 5000 && hidden > 5000, "{seen} shown, {hidden} hidden");
}

#[test]
fn checking_is_fast() {
    let mut rng = Rng::new(1);
    let me = me();
    let rules: Vec<_> =
        (0..2000).map(|_| Rule::parse(&format!("O:{me}G:{me}{}", random_rule(&mut rng, "SY").0)).unwrap()).collect();
    let user = User::current().unwrap();
    let start = Instant::now();
    let open = rules.iter().filter(|rule| user.can_list(rule).unwrap()).count();
    let time = start.elapsed();
    println!("{} rules checked in {:.2} ms, {open} open", rules.len(), time.as_secs_f64() * 1e3);
    assert!(open > 0 && open < rules.len());
}
