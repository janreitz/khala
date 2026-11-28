//! Scores the whole golden corpus (5000 paths, and 100x that to leave the
//! cache) for typical queries. Compares the shipped scorer, its scalar-search
//! variant, and nucleo-matcher (bake-off reference only).
//!
//! Criterion reports time per whole-corpus pass; divide by the path count for
//! ns/path (throughput is reported per path).

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use khala_core::fuzzy;
use nucleo_matcher::{Config, Matcher, Utf32Str};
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
            if name != "5k" {
                continue; // nucleo is only here as a reference point
            }
            let qs = q.to_string();
            g.bench_with_input(BenchmarkId::new("nucleo", q), &qs, |b, qs| {
                let mut cfg = Config::DEFAULT.match_paths();
                cfg.normalize = false;
                let mut m = Matcher::new(cfg);
                let mut nb = Vec::new();
                let needle = Utf32Str::new(qs, &mut nb);
                let mut hb = Vec::new();
                b.iter_batched(
                    || (),
                    |()| {
                        let mut n = 0u32;
                        let mut sum = 0u32;
                        for &(o, l) in spans.iter() {
                            // Corpus is valid UTF-8; real paths would need a
                            // lossy conversion for non-UTF-8 names.
                            let s = std::str::from_utf8(&data[o..o + l]).unwrap();
                            if let Some(sc) = m.fuzzy_match(Utf32Str::new(s, &mut hb), needle) {
                                n += 1;
                                sum += u32::from(sc);
                            }
                        }
                        black_box((n, sum))
                    },
                    BatchSize::SmallInput,
                )
            });
        }
        g.finish();
    }
}

criterion_group!(benches, bench);
criterion_main!(benches);
