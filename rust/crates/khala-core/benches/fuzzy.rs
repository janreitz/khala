//! Scores the whole golden corpus (5000 paths, and 100x that to leave the
//! cache) for typical queries. Compares the shipped scorer with its
//! scalar-search variant. (Phase 1B also measured nucleo-matcher: 4-10x
//! slower, and its Unicode folding changes the match set; see rust/PLAN.md.)
//!
//! Criterion reports time per whole-corpus pass; divide by the path count for
//! ns/path (throughput is reported per path).

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use khala_core::fuzzy;
use std::hint::black_box;

const QUERIES: &[&str] = &[
    "a", "ma", "cfg", "fbar", "readme", "srcutil", "khalaini", "mkfl", // sparse matches
    "zzqw", // no matches
];

fn load() -> (Vec<u8>, Vec<(usize, usize)>) {
    let raw = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../goldens/fuzzy/corpus.txt"
    ))
    .unwrap();
    let mut data = Vec::new();
    let mut spans = Vec::new();
    for line in raw.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        spans.push((data.len(), line.len()));
        data.extend_from_slice(line);
    }
    (data, spans)
}

fn bench(c: &mut Criterion) {
    let (data, spans) = load();
    let big_spans: Vec<(usize, usize)> = (0..100).flat_map(|_| spans.iter().copied()).collect();

    for (name, spans) in [("5k", &spans), ("500k", &big_spans)] {
        let mut g = c.benchmark_group(format!("fuzzy/{name}"));
        g.throughput(Throughput::Elements(spans.len() as u64));
        if name == "500k" {
            g.sample_size(20);
        }
        for q in QUERIES {
            let ql = fuzzy::lowercase_query(q);
            g.bench_with_input(BenchmarkId::new("memchr", q), &ql, |b, ql| {
                b.iter(|| {
                    let mut n = 0u32;
                    let mut sum = 0.0f32;
                    for &(o, l) in spans.iter() {
                        if let Some(s) = fuzzy::score(&data[o..o + l], ql) {
                            n += 1;
                            sum += s;
                        }
                    }
                    black_box((n, sum))
                })
            });
            g.bench_with_input(BenchmarkId::new("scalar", q), &ql, |b, ql| {
                b.iter(|| {
                    let mut n = 0u32;
                    let mut sum = 0.0f32;
                    for &(o, l) in spans.iter() {
                        if let Some(s) = fuzzy::score_with::<false, false>(&data[o..o + l], ql) {
                            n += 1;
                            sum += s;
                        }
                    }
                    black_box((n, sum))
                })
            });
        }
        g.finish();
    }
}

criterion_group!(benches, bench);
criterion_main!(benches);
