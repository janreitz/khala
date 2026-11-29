//! Phase 4 parity benchmark, the Rust half of `rust/tools/parity_bench.cpp`.
//!
//! `cargo run --release -p khala-core --example parity_bench -- ROOT INDEX_RUNS SESSION_RUNS`
//!
//! Both programs index ROOT with the same ignore list (`/proc` and the usual
//! VCS/tooling directory names) INDEX_RUNS times, then run the same typing
//! session SESSION_RUNS times against a fresh ranker each, and print one
//! line per measurement:
//!   index <ms> <entries>
//!   key <query> <ms>
//!   mem <VmRSS kB> <VmHWM kB>
//! The time per keystroke runs from the request to the first complete update
//! for that query. `rust/tools/parity_compare.py` turns both outputs into a
//! table.

use khala_core::fuzzy::lowercase_query;
use khala_core::index::StreamingIndex;
use khala_core::indexer::{ScanOptions, scan_streaming};
use khala_core::ranker::{ResultUpdate, StreamingRanker};
use khala_core::slot::LastWriterWins;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SESSION: &[&str] = &[
    "s", "sr", "src", "src/", "src/m", "src/ma", "src/mai", "src/main", "src/mai", "src/ma",
    "src/m", "src/", "src", "sr", "s", "c", "co", "con", "conf", "confi", "config", "p", "py",
    "pyt", "pyth", "pytho", "python", "python3",
];
const IGNORE_DIR_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".idea",
    ".svn",
    ".vscode",
    "__pycache__",
    "env",
    "node_modules",
];

fn arg(n: usize, default: &str) -> String {
    std::env::args().nth(n).unwrap_or_else(|| default.into())
}

fn memory_line() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.split_whitespace().next())
            .unwrap_or("0")
            .to_owned()
    };
    format!("mem {} {}", field("VmRSS:"), field("VmHWM:"))
}

fn main() {
    let root = arg(1, "/usr");
    let index_runs: usize = arg(2, "5").parse().expect("INDEX_RUNS");
    let session_runs: usize = arg(3, "20").parse().expect("SESSION_RUNS");
    let options = ScanOptions {
        roots: vec![root.into()],
        ignore_dirs: ["/proc".into()].into(),
        ignore_dir_names: IGNORE_DIR_NAMES.iter().map(Into::into).collect(),
        ..Default::default()
    };

    let mut index = Arc::new(StreamingIndex::new());
    for _ in 0..index_runs.max(1) {
        index = Arc::new(StreamingIndex::new());
        let start = Instant::now();
        scan_streaming(&options, &index, &AtomicBool::new(false));
        println!(
            "index {:.3} {}",
            start.elapsed().as_secs_f64() * 1000.0,
            index.total_files()
        );
    }

    for _ in 0..session_runs {
        let slot = Arc::new(LastWriterWins::<ResultUpdate>::new());
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let ranker = StreamingRanker::new(
            Arc::clone(&index),
            slot.clone(),
            Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            }),
        );
        for &query in SESSION {
            let q = String::from_utf8(lowercase_query(query)).unwrap();
            while slot.take().is_some() {}
            while rx.try_recv().is_ok() {}
            let t = Instant::now();
            ranker.update_request(q.clone(), 40);
            loop {
                rx.recv_timeout(Duration::from_secs(30))
                    .expect("ranker timed out");
                if let Some(u) = slot.take()
                    && u.query == q
                    && u.scan_complete
                {
                    break;
                }
            }
            println!("key {query} {:.3}", t.elapsed().as_secs_f64() * 1000.0);
        }
    }
    println!("{}", memory_line());
}
