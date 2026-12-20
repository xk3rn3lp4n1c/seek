//! Fuzzy path scoring throughput: 100k synthetic paths with three patterns
//! (architecture §13.2).

mod common;

use std::hint::black_box;

use common::*;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use rayon::prelude::*;
use seek::search::fuzzy::FuzzyQuery;

fn bench_fuzzy(c: &mut Criterion) {
    let paths = synthetic_paths(100_000);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let mut group = c.benchmark_group("fuzzy");
    group.sample_size(10);
    group.throughput(Throughput::Elements(paths.len() as u64));
    for needle in ["usrcontrlr", "tctrl", "src main rs"] {
        let query = FuzzyQuery::new(needle).unwrap();
        let pattern = query.pattern();
        group.bench_function(format!("score_100k/{needle:?}"), |b| {
            b.iter(|| {
                let count = pool.install(|| {
                    paths
                        .par_iter()
                        .map_init(
                            || Matcher::new(Config::DEFAULT),
                            |matcher, path| {
                                let mut buf = Vec::new();
                                pattern
                                    .score(Utf32Str::new(path, &mut buf), matcher)
                                    .is_some()
                            },
                        )
                        .filter(|matched| *matched)
                        .count()
                });
                black_box(count)
            });
        });
    }
    // Also exercise the top-level helper (positions computed for top-N only).
    let query = FuzzyQuery::new("usrcontrlr").unwrap();
    let candidates: Vec<seek::search::fuzzy::FuzzyCandidate> = paths
        .iter()
        .map(|path| seek::search::fuzzy::FuzzyCandidate {
            haystack: path.clone(),
            display: path.clone(),
            abs: std::path::PathBuf::from(path),
            root: std::path::PathBuf::from("/root"),
            root_id: None,
            is_dir: false,
            position_offset: 0,
        })
        .collect();
    group.bench_function("rank_100k_top100", |b| {
        b.iter(|| {
            let (hits, total) =
                seek::search::fuzzy::fuzzy_rank(&pool, &query, candidates.clone(), 100);
            black_box((hits.len(), total))
        });
    });
    group.finish();
}

criterion_group!(benches, bench_fuzzy);
criterion_main!(benches);
