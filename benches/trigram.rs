//! Trigram build, candidate lookup and decode throughput (architecture §13.2).
//!
//! Synthetic corpus: every document contains the word "commonword" (common
//! posting), every 20th contains "mediumterm" (~1k docs), and 10 documents
//! contain "rareunique". Candidate counts are reported through the benchmark
//! ids (`rare/10candidates`, ...).

mod common;

use std::hint::black_box;
use std::time::Duration;

use common::*;
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use seek::search::trigram::{MAX_CANDIDATES, extract_trigrams, query_trigrams};
use seek::storage::trigrams::{Candidates, TrigramIndexBuilder, TrigramIndexReader};

const DOC_COUNT: usize = 20_000;
const DOC_LEN: usize = 200;

fn bench_trigram(c: &mut Criterion) {
    let mut docs = synthetic_docs(DOC_COUNT, DOC_LEN);
    for (i, doc) in docs.iter_mut().enumerate() {
        let marker = if i < 10 {
            "\nrareunique\n"
        } else if i % 20 == 0 {
            "\nmediumterm\n"
        } else {
            "\ncommonword\n"
        };
        let marker = marker.as_bytes();
        if doc.len() >= marker.len() {
            let start = doc.len() - marker.len();
            doc[start..].copy_from_slice(marker);
        }
    }
    let doc_trigrams: Vec<Vec<u32>> = docs.iter().map(|doc| extract_trigrams(doc)).collect();
    let total_bytes: u64 = docs.iter().map(|doc| doc.len() as u64).sum();

    let mut group = c.benchmark_group("trigram");
    group.sample_size(10);

    // Build: add all documents in ascending doc-id order.
    group.throughput(Throughput::Bytes(total_bytes));
    group.bench_function("build_20k_docs", |b| {
        b.iter(|| {
            let mut builder = TrigramIndexBuilder::new();
            for (doc_id, tris) in doc_trigrams.iter().enumerate() {
                builder.add_doc(doc_id as u32, tris);
            }
            black_box((builder.entry_count(), builder.posting_count()))
        });
    });

    // Write the index once for query benchmarks.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trigrams.bin");
    let mut builder = TrigramIndexBuilder::new();
    for (doc_id, tris) in doc_trigrams.iter().enumerate() {
        builder.add_doc(doc_id as u32, tris);
    }
    builder.finish(&path).unwrap();
    let reader = TrigramIndexReader::open(&path, None).unwrap();

    group.throughput(Throughput::Elements(1));
    for (label, needle) in [
        ("rare", "rareunique"),
        ("medium", "mediumterm"),
        ("common", "commonword"),
        ("absent", "zzzzabsentzzzz"),
    ] {
        let tris = query_trigrams(needle.as_bytes());
        let found = reader.candidates(&tris, MAX_CANDIDATES).unwrap();
        let candidates = match &found {
            Candidates::Docs(ids) => ids.len(),
            Candidates::TooMany { smallest } => *smallest as usize,
            Candidates::Empty => 0,
        };
        group.bench_with_input(
            BenchmarkId::new("candidates", format!("{label}/{candidates}candidates")),
            &tris,
            |b, tris| {
                b.iter(|| {
                    let result = reader.candidates(black_box(tris), MAX_CANDIDATES).unwrap();
                    black_box(result)
                });
            },
        );
        if let Candidates::Docs(ids) = &found {
            group.bench_with_input(
                BenchmarkId::new("decode", format!("{label}/{candidates}candidates")),
                ids,
                |b, ids| {
                    b.iter(|| {
                        let mut id = 0u32;
                        for &candidate in ids {
                            id = id.wrapping_add(candidate);
                        }
                        black_box(id)
                    });
                },
            );
        } else {
            // Re-query on the absent needle to keep group symmetry.
            group.bench_with_input(
                BenchmarkId::new("lookup", format!("{label}/{candidates}candidates")),
                &tris,
                |b, tris| {
                    b.iter(|| {
                        black_box(reader.candidates(black_box(tris), MAX_CANDIDATES).unwrap())
                    });
                },
            );
        }
    }
    group.measurement_time(Duration::from_millis(500));
    group.finish();
}

criterion_group!(benches, bench_trigram);
criterion_main!(benches);
