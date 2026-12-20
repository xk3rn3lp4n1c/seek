//! Per-file verification throughput: `scanner::search_content` on 64 KiB files
//! with a literal and a regex needle (architecture §13.2).

mod common;

use std::hint::black_box;
use std::ops::ControlFlow;

use common::*;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use seek::scanner::{FileItem, search_content};
use seek::search::ContentMatcher;
use seek::search::literal::LiteralMatcher;
use seek::search::regex::RegexMatcher;

const FILE_SIZE: usize = 64 * 1024;

fn content_with_hits(seed: u64) -> Vec<u8> {
    let mut buf = synthetic_text(FILE_SIZE, seed);
    for (needle, stride) in [
        (&b"needle"[..], 1024usize),
        (b"TODO", 2048),
        (b"FIXME", 3072),
    ] {
        let mut pos = 512;
        while pos + needle.len() < buf.len() {
            buf[pos..pos + needle.len()].copy_from_slice(needle);
            pos += stride;
        }
    }
    buf
}

fn bench_verify(c: &mut Criterion) {
    let mut group = c.benchmark_group("verify");
    group.sample_size(10);
    group.throughput(Throughput::Bytes(FILE_SIZE as u64));
    let buffers = [content_with_hits(0x1111), content_with_hits(0x2222)];
    let literal = ContentMatcher::Literal(LiteralMatcher::new("needle", false).unwrap());
    let regex = ContentMatcher::Regex(RegexMatcher::new("TODO|FIXME", false).unwrap());
    let mut count = 0usize;
    let mut emit = |item: FileItem<'_>| -> ControlFlow<()> {
        if matches!(item, FileItem::Match { .. }) {
            count += 1;
        }
        ControlFlow::Continue(())
    };

    group.bench_function("literal_5_bytes", |b| {
        b.iter(|| {
            let mut total = 0u64;
            for buf in &buffers {
                let mut sink = |item: FileItem<'_>| -> ControlFlow<()> {
                    if matches!(item, FileItem::Match { .. }) {
                        total += 1;
                    }
                    ControlFlow::Continue(())
                };
                let outcome = search_content(black_box(buf), &literal, 0, &mut sink);
                black_box(outcome.matches);
            }
            black_box(total)
        });
    });
    group.bench_function("regex_TODO_FIXME", |b| {
        b.iter(|| {
            let mut total = 0u64;
            for buf in &buffers {
                let mut sink = |item: FileItem<'_>| -> ControlFlow<()> {
                    if matches!(item, FileItem::Match { .. }) {
                        total += 1;
                    }
                    ControlFlow::Continue(())
                };
                let outcome = search_content(black_box(buf), &regex, 0, &mut sink);
                black_box(outcome.matches);
            }
            black_box(total)
        });
    });
    let _ = &mut emit;
    let _ = count;
    group.finish();
}

criterion_group!(benches, bench_verify);
criterion_main!(benches);
