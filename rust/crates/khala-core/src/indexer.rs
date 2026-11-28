//! Parallel, streaming filesystem scan.
//!
//! Ports `scan_filesystem_streaming` and `scan_subtree_streaming` from
//! `src/indexer.cpp`: expand the roots breadth-first until there are at least
//! `4 × available_parallelism` directories, emit those top entries, then scan
//! the subtrees on worker threads, each emitting chunks of at most
//! [`MAX_CHUNK_SIZE`] paths into the index as it goes. Directories are
//! indexed too, not only files. Permission errors and unreadable entries are
//! skipped and logged, not fatal.
//!
//! Deviation: the scan is cancellable via `stop`. The C++ can't be stopped,
//! which is why quitting khala waits for the full scan of `/` to finish.

use crate::index::StreamingIndex;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

/// Maximum number of paths per index chunk. The ranker stores local indices
/// within a chunk as `u16`, so this must stay below 65536.
pub const MAX_CHUNK_SIZE: usize = 1024;

#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub roots: Vec<PathBuf>,
    /// Full paths whose subtrees are skipped (the directory itself too)
    pub ignore_dirs: BTreeSet<PathBuf>,
    /// Directory names skipped wherever they occur, e.g. `.git`
    pub ignore_dir_names: BTreeSet<OsString>,
}

/// Scans `options.roots` into `index` and marks the scan complete when done,
/// also when stopped early or when no root is readable. Returns once all
/// worker threads have finished. Checks `stop` regularly (at least once per
/// directory) and returns promptly once it's set.
pub fn scan_streaming(options: &ScanOptions, index: &StreamingIndex, stop: &AtomicBool) {
    let _ = (options, index, stop);
    todo!()
}
