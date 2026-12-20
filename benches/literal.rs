//! Literal / case-insensitive matcher throughput (architecture §13.2).

mod common;

use std::hint::black_box;

use common::*;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use seek::search::literal::LiteralMatcher;

fn bench_literal(c: &mut Criterion) {
    let mut group = c.benchmark_group("literal");
    group.sample_size(10);
    let needles: [(&str, &str); 3] = [
        ("len3", "fn "),
        ("len8", "needle_v"),
        ("len32", "controller_service_repository_han"),
    ];
    for (label, needle) in needles {
        for size in [1usize << 20, 8 << 20] {
            let mut buf = synthetic_text(size, 0x1234_5678 ^ size as u64);
            // Make sure hits exist near the end as well as misses.
            let pat = needle.as_bytes();
            for pos in (0..buf.len().saturating_sub(pat.len())).step_by(4096) {
                buf[pos..pos + pat.len()].copy_from_slice(pat);
            }
            let matcher = LiteralMatcher::new(needle, false).unwrap();
            group.throughput(Throughput::Bytes(size as u64));
            group.bench_function(format!("cs/{label}/{size}B"), |b| {
                b.iter(|| black_box(matcher.find_line_matches(black_box(&buf)).len()));
            });
            let matcher_ci = LiteralMatcher::new(needle, true).unwrap();
            group.bench_function(format!("ci/{label}/{size}B"), |b| {
                b.iter(|| black_box(matcher_ci.find_line_matches(black_box(&buf)).len()));
            });
        }
    }
    // No-hit case on 1 MiB.
    let buf = synthetic_text(1 << 20, 0xABCD_EF01);
    let matcher = LiteralMatcher::new("zzzz_not_present_zzzz", false).unwrap();
    group.throughput(Throughput::Bytes(buf.len() as u64));
    group.bench_function("cs/nohit/1MB", |b| {
        b.iter(|| black_box(matcher.find_line_matches(black_box(&buf)).len()));
    });
    group.finish();
}

criterion_group!(benches, bench_literal);
criterion_main!(benches);
