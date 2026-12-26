//! Checks on generated data. `ggb-bench verify` does the same comparison on larger sets.

use std::fs;
use std::sync::atomic::AtomicBool;

use ggb_bench::generate::Generator;
use ggb_bench::queries::{Kind, sample};
use ggb_bench::reference::Reference;
use ggb_bench::rng::Rng;
use ggb_core::{Index, IndexBuilder, Order, Query};

fn build(count: usize, seed: u64) -> (Index, Reference) {
    let mut generator = Generator::new(count, seed);
    let mut builder = IndexBuilder::with_capacity(count);
    let mut reference = Reference::default();
    for id in 0..count {
        let entry = generator.next_entry(id);
        builder.push(entry).unwrap();
        reference.push(entry);
    }
    let (index, detached) = builder.finish().unwrap();
    assert_eq!(detached, 0);
    (index, reference)
}

#[test]
fn core_agrees_with_the_reference() {
    let mut matched = 0;
    // Sizes on both sides of a chunk boundary.
    for (seed, count) in [(1, 1), (2, 300), (3, 8192), (4, 8193), (5, 20_000)] {
        let (index, reference) = build(count, seed);
        let mut rng = Rng::new(seed);
        for round in 0..220 {
            let mut sample = sample(&index, Kind::ALL[round % Kind::ALL.len()], &mut rng);
            let mut query: Query = sample.text.parse().unwrap();
            query.order = Order::ALL[round / Kind::ALL.len() % Order::ALL.len()];
            sample.meaning.order = query.order;
            let expected = reference.search(&sample.meaning);
            for limit in [count, 200, 3] {
                let results = index.search(&query, limit, &AtomicBool::new(false)).unwrap();
                assert_eq!(results.total, expected.len(), "{:?}", sample.text);
                assert_eq!(results.ids, expected[..expected.len().min(limit)], "{:?}", sample.text);
            }
            matched += usize::from(!expected.is_empty());
        }
    }
    assert!(matched > 500, "too few queries found anything: {matched}");
}

#[test]
fn threads_and_saving_do_not_change_results() {
    let (index, _) = build(50_000, 9);
    let folder = std::env::temp_dir().join(format!("ggb-agree-test-{}", std::process::id()));
    fs::create_dir(&folder).unwrap();
    let (path, again) = (folder.join("a.ggb"), folder.join("b.ggb"));
    index.save(&path).unwrap();
    // The same seed gives the same file.
    build(50_000, 9).0.save(&again).unwrap();
    assert_eq!(fs::read(&path).unwrap(), fs::read(&again).unwrap());
    let loaded = Index::load(&path).unwrap();
    fs::remove_dir_all(&folder).unwrap();

    let pool = |threads| rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
    let (one, many) = (pool(1), pool(16));
    let mut rng = Rng::new(9);
    for round in 0..330 {
        let sample = sample(&index, Kind::ALL[round % Kind::ALL.len()], &mut rng);
        let order = Order::ALL[round / Kind::ALL.len() % Order::ALL.len()];
        let query = sample.text.parse::<Query>().unwrap().sorted(order);
        let go = AtomicBool::new(false);
        let expected = one.install(|| index.search(&query, 200, &go));
        assert_eq!(many.install(|| index.search(&query, 200, &go)), expected, "{:?}", sample.text);
        assert_eq!(many.install(|| loaded.search(&query, 200, &go)), expected, "{:?}", sample.text);
    }
}

#[test]
fn strange_queries_do_not_panic() {
    let (index, _) = build(500, 3);
    let parts = [
        "\"",
        " ",
        ":",
        "ext:",
        "size:",
        "date:",
        "under:",
        ">",
        "<=",
        "..",
        "2024",
        "-",
        "02",
        "9",
        "k",
        "tb",
        "\\",
        "/",
        "C:",
        ",",
        ".",
        "é",
        "İ",
        "🎉",
        "\0",
        "a",
        "999999999999999999999",
    ];
    let mut rng = Rng::new(7);
    let mut accepted = 0;
    for _ in 0..100_000 {
        let text: String = (0..rng.below(8)).map(|_| *rng.pick(&parts)).collect();
        if let Ok(query) = text.parse::<Query>() {
            accepted += 1;
            index.search(&query, 5, &AtomicBool::new(false)).unwrap();
        }
    }
    assert!(accepted > 1000);
}
