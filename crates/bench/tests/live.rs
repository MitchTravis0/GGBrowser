//! Applies random changes to an index and compares it with a fresh one.

use std::sync::atomic::AtomicBool;

use ggb_bench::drive::Drive;
use ggb_bench::queries::{Kind, sample};
use ggb_bench::rng::Rng;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use ggb_core::{Change, Index, Live, Order, Query, Visible};

type Found = (Vec<u8>, u64, i64);

fn details(index: &Index, ids: &[u32]) -> Vec<Found> {
    let mut found: Vec<_> = ids.iter().map(|&id| (index.path(id, b'\\'), index.size(id), index.modified(id))).collect();
    found.sort();
    found
}

fn can_list(file: u64) -> bool {
    file == 1 || !Rng::new(file).one_in(12)
}

/// Every search must find the same things in the same order, though their IDs differ.
fn assert_same(live: &Live, drive: &Drive, queries: usize, rng: &mut Rng) -> usize {
    let (fresh, reference, files) = drive.build();
    let index = live.index();
    assert_eq!((live.count(), live.waiting()), (drive.len(), 0));
    let visible = index.visible(|id| can_list(live.file(id)));
    assert_space(live, &visible, rng);
    let go = AtomicBool::new(false);
    let mut matched = 0;
    for round in 0..queries {
        // Start with an empty query, which finds everything.
        let sample = sample(&fresh, Kind::ALL[round % Kind::ALL.len()], rng);
        let (text, mut meaning) = if round == 0 { Default::default() } else { (sample.text, sample.meaning) };
        meaning.order = Order::ALL[rng.below(Order::ALL.len())];
        let query = text.parse::<Query>().unwrap().sorted(meaning.order);
        let may_list = |id: u32| can_list(files[id as usize]);
        for (expected, all, top) in [
            (
                reference.search(&meaning),
                index.search(&query, usize::MAX, &go).unwrap(),
                index.search(&query, 50, &go).unwrap(),
            ),
            (
                reference.search_visible(&meaning, &may_list),
                index.search_visible(&query, &visible, usize::MAX, &go).unwrap(),
                index.search_visible(&query, &visible, 50, &go).unwrap(),
            ),
        ] {
            assert_eq!((all.total, top.total), (expected.len(), expected.len()), "{text:?}");
            assert_eq!(details(index, &all.ids), details(&fresh, &expected), "{text:?}");
            let names = |index: &Index, ids: &[u32]| ids.iter().map(|&id| index.name(id).to_vec()).collect::<Vec<_>>();
            assert_eq!(names(index, &all.ids), names(&fresh, &expected), "{text:?}");
            assert_eq!(top.ids, all.ids[..all.ids.len().min(50)], "{text:?}");
            matched += usize::from(!expected.is_empty());
        }
    }
    matched
}

/// Follows every file up to the folder. A file with several names counts at any one of them.
fn assert_space(live: &Live, visible: &Visible, rng: &mut Rng) {
    let index = live.index();
    let folders: Vec<_> = (0..index.len() as u32).filter(|&id| index.is_dir(id) && visible.contains(id)).collect();
    for at in [0, folders[rng.below(folders.len())]] {
        let (mut size, mut files, mut counted) = ((0, 0), 0, HashSet::new());
        let mut below = BTreeSet::new();
        for id in (0..index.len() as u32).filter(|&id| visible.contains(id)) {
            if std::iter::successors(Some(id), |&id| index.parent(id)).any(|above| above == at) {
                below.insert(id);
                files += u64::from(!index.is_dir(id));
                if counted.insert(live.file(id)) {
                    size = (size.0 + index.size(id), size.1 + index.used(id));
                }
            }
        }
        let large: BTreeSet<_> =
            below.iter().filter(|&&id| id != at && !index.is_dir(id) && index.size(id) > 9).copied().collect();
        let got = index.sizes_below(at, Some(visible), 10);
        assert!(
            got.len() == large.len() && got.iter().all(|(size, id)| large.contains(id) && *size == index.size(*id))
        );
        let all = live.space(at, visible, usize::MAX - 1, usize::MAX);
        assert_eq!((all[0].size, all[0].used, all[0].files), (size.0, size.1, files));
        let mut inside = BTreeMap::<u32, (u64, u64, u64)>::new();
        for one in &all[1..] {
            let folder = one.parent.unwrap();
            assert_eq!(index.parent(one.id), Some(all[folder as usize].id));
            let sum = inside.entry(folder).or_default();
            *sum = (sum.0 + one.size, sum.1 + one.used, sum.2 + one.files);
        }
        // What isn't listed takes no space.
        for (folder, sum) in inside {
            let whole = all[folder as usize];
            let own = index.used(whole.id);
            assert!(sum.1 + own == whole.used && sum.2 <= whole.files, "{sum:?} in {whole:?}");
        }
        let ids: BTreeSet<_> = all.iter().map(|one| one.id).collect();
        assert_eq!(ids.len(), all.len());
        assert!(
            ids.is_subset(&below)
                && below.difference(&ids).all(|&id| index.used(id) == 0 || live.space(at, visible, 0, 1)[0].used > 0)
        );
        let few = live.space(at, visible, 5, 20);
        assert!(few.len() <= 20 && few[1..].iter().zip(&all[1..]).take(5).all(|(a, b)| a == b));
    }
}

/// Halfway through, the index can't be right yet, but it must hold together.
fn assert_sound(live: &Live) {
    let index = live.index();
    let all = index.search(&"".parse().unwrap(), usize::MAX, &AtomicBool::new(false)).unwrap();
    assert_eq!(index.visible(|_| true).count(), all.total);
    for id in all.ids {
        assert!(index.path(id, b'\\').starts_with(b"C:"));
    }
}

fn random_changes(seed: u64, count: usize, steps: usize) {
    let mut drive = Drive::new(count, seed);
    let mut rng = Rng::new(seed);
    let (index, _, files) = drive.build();
    let mut live = Live::new(index, files, &[]);
    let mut read = drive.journal.len();
    let mut late: Vec<Change> = Vec::new();
    let (mut matched, mut compacted, mut waited) = (0, 0, 0);
    for step in 1..=steps {
        let before = drive.journal.len();
        drive.step();
        // Some files are looked up at once, the others later.
        if rng.one_in(2) {
            late.extend(drive.journal[before..].iter().map(|&file| drive.look_up(file)));
        }
        if rng.one_in(20) {
            // Now and then start again from an older position, as after a crash.
            if rng.one_in(5) {
                read = read.saturating_sub(rng.below(200));
            }
            let end = read + rng.below(drive.journal.len() - read + 1);
            late.extend(drive.journal[read..end].iter().map(|&file| drive.look_up(file)));
            read = end;
            live.apply(&late).unwrap();
            late.clear();
            waited += usize::from(live.waiting() > 0);
            assert_sound(&live);
        }
        if rng.one_in(300) {
            live.compact();
            compacted += 1;
            assert_sound(&live);
        }
        if step % (steps / 5) == 0 {
            late.extend(drive.journal[read..].iter().map(|&file| drive.look_up(file)));
            read = drive.journal.len();
            // The order of different files doesn't matter once each has its final state.
            let mut last = std::mem::take(&mut late);
            for at in (1..last.len()).rev() {
                last.swap(at, rng.below(at + 1));
            }
            let ids: std::collections::BTreeSet<u64> = last.iter().map(|change| change.file).collect();
            last.extend(ids.into_iter().map(|file| drive.look_up(file)));
            live.apply(&last).unwrap();
            matched += assert_same(&live, &drive, 60, &mut rng);
        }
    }
    assert!(matched > 100 && compacted > 0 && waited > 0, "{matched} {compacted} {waited}");
}

#[test]
fn small_drives() {
    for seed in 0..12 {
        random_changes(seed, 40, 2500);
    }
}

#[test]
fn medium_drive() {
    random_changes(100, 3000, 6000);
}

#[test]
fn larger_than_one_chunk() {
    random_changes(200, 10_000, 4000);
}

#[test]
fn changes_from_nothing() {
    // Every file arrives as a change, in the wrong order.
    let drive = Drive::new(9000, 5);
    let mut live = Live::new(ggb_core::IndexBuilder::default().finish().unwrap().0, Vec::new(), &[]);
    let mut files = drive.journal.clone();
    files.reverse();
    for part in files.chunks(1000) {
        live.apply(&part.iter().map(|&file| drive.look_up(file)).collect::<Vec<_>>()).unwrap();
        assert_sound(&live);
    }
    assert_same(&live, &drive, 30, &mut Rng::new(5));
}

#[test]
fn saving_after_changes() {
    let mut drive = Drive::new(2000, 8);
    let (index, _, files) = drive.build();
    let mut live = Live::new(index, files, &[]);
    let read = drive.journal.len();
    (0..500).for_each(|_| drive.step());
    live.apply(&drive.journal[read..].iter().map(|&file| drive.look_up(file)).collect::<Vec<_>>()).unwrap();
    let folder = std::env::temp_dir().join(format!("ggb-live-test-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let path = folder.join("a.ggb");
    let refused = live.index().save(&path).is_err() && !path.exists();
    live.compact();
    live.index().save(&path).unwrap();
    let loaded = Index::load(&path).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(refused);
    let files = (0..loaded.len() as u32).map(|id| live.file(id)).collect();
    assert_same(&Live::new(loaded, files, &[]), &drive, 30, &mut Rng::new(8));
}
