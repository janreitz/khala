//! `cargo run --release -p khala-core --example ranker_bench -- [root]`
//!
//! Indexes `root` (default `/usr`) completely, then simulates typing and
//! backspacing, printing the time from each request to its complete update.
//! The first keystroke scans everything; later ones refine (or hit the
//! cache when backspacing).

use khala_core::fuzzy::lowercase_query;
use khala_core::index::StreamingIndex;
use khala_core::indexer::{ScanOptions, scan_streaming};
use khala_core::ranker::{ResultUpdate, StreamingRanker};
use khala_core::slot::LastWriterWins;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn main() {
    let root = std::env::args().nth(1).unwrap_or_else(|| "/usr".into());
    let index = Arc::new(StreamingIndex::new());
    let start = Instant::now();
    scan_streaming(
        &ScanOptions {
            roots: vec![root.clone().into()],
            ..Default::default()
        },
        &index,
        &AtomicBool::new(false),
    );
    println!(
        "indexed {} entries under {root} in {} ms",
        index.total_files(),
        start.elapsed().as_millis()
    );

    let slot = Arc::new(LastWriterWins::<ResultUpdate>::new());
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let ranker = StreamingRanker::new(
        index,
        slot.clone(),
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
    );

    let session = [
        "s", "sr", "src", "src/", "src/m", "src/ma", "src/mai", "src/main", "src/mai", "src/ma",
        "src/m", "src/", "src", "sr", "s", "p", "py", "pyt", "pyth", "pytho", "python",
    ];
    for query in session {
        let q = String::from_utf8(lowercase_query(query)).unwrap();
        while slot.take().is_some() {}
        while rx.try_recv().is_ok() {}
        let t = Instant::now();
        ranker.update_request(q.clone(), 40);
        let update = loop {
            rx.recv_timeout(Duration::from_secs(30))
                .expect("ranker timed out");
            if let Some(u) = slot.take()
                && u.query == q
                && u.scan_complete
            {
                break u;
            }
        };
        println!(
            "{query:<10} {:>8.2} ms  {:>7} matches",
            t.elapsed().as_secs_f64() * 1000.0,
            update.total_matches
        );
    }
}
