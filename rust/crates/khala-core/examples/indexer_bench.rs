//! `cargo run --release -p khala-core --example indexer_bench -- [root...]`
//!
//! Scans the given roots (default `/usr`) several times and prints entries
//! found and wall time. Counterpart of the streaming part of
//! `src/indexer_benchmark.cpp`.

use khala_core::index::StreamingIndex;
use khala_core::indexer::{ScanOptions, scan_streaming};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn main() {
    let mut roots: Vec<_> = std::env::args_os().skip(1).map(Into::into).collect();
    if roots.is_empty() {
        roots.push("/usr".into());
    }
    let options = ScanOptions {
        roots,
        ..Default::default()
    };
    for run in 1..=4 {
        let index = StreamingIndex::new();
        let start = Instant::now();
        scan_streaming(&options, &index, &AtomicBool::new(false));
        println!(
            "run {run}: {} entries in {} chunks, {} ms",
            index.total_files(),
            index.available_chunks(),
            start.elapsed().as_millis()
        );
    }
}
