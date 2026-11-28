//! Ranking: a background worker for file search, and a simple top-n ranker
//! for small lists (apps, commands).
//!
//! [`StreamingRanker`] ports `src/ranker.{h,cpp}` including the incremental
//! refinement added in commit 0dbfe6d: a stack of query states for the
//! prefixes typed so far, so extending the query only re-checks the previous
//! matches and backspacing returns a cached state; a min-heap of the top
//! results that grows geometrically when the UI asks for more; cache
//! invalidation on index generation changes; wake-ups on query changes,
//! pause and drop even while waiting for new chunks.
//! Its tests port `src/ranker_test.cpp` (every result checked against a full
//! scan).

use crate::index::StreamingIndex;
use crate::slot::LastWriterWins;
use std::sync::Arc;

/// One ranked file search result.
#[derive(Debug, Clone, PartialEq)]
pub struct FileResult {
    /// Raw path bytes, see [`crate::platform::path_bytes`]
    pub path: Vec<u8>,
    pub score: f32,
}

/// A snapshot of file search results, sent from the ranker to the UI.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResultUpdate {
    /// Best first, at most the requested count
    pub results: Vec<FileResult>,
    /// The (lowercased) query these results belong to. Updates for an older
    /// query can still arrive after the query changed; the UI must ignore
    /// those. (The C++ adds this field but doesn't check it yet.)
    pub query: String,
    pub scan_complete: bool,
    pub total_files: usize,
    pub processed_chunks: usize,
    /// Number of matches overall, not just the ones in `results`
    pub total_matches: usize,
}

/// Called after each update is written, from the ranker's thread. Frontends
/// use it to wake their event loop (e.g. `egui::Context::request_repaint`).
pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// Ranks the index on a worker thread and publishes results to a slot.
/// Dropping it stops and joins the worker promptly, also mid-scan.
pub struct StreamingRanker {
    // Implementation-defined: shared request state, flags, worker handle
}

impl StreamingRanker {
    pub fn new(
        index: Arc<StreamingIndex>,
        results: Arc<LastWriterWins<ResultUpdate>>,
        notify: Notify,
    ) -> Self {
        let _ = (index, results, notify);
        todo!()
    }

    /// `query` must already be lowercased ([`crate::fuzzy::lowercase_query`]).
    /// The empty query produces no results.
    pub fn update_query(&self, query: String) {
        let _ = query;
        todo!()
    }

    /// How many results the UI needs (visible rows plus look-ahead)
    pub fn update_requested_count(&self, count: usize) {
        let _ = count;
        todo!()
    }

    /// Both at once, so the worker never sees one without the other
    pub fn update_request(&self, query: String, count: usize) {
        let _ = (query, count);
        todo!()
    }

    /// Stops producing updates (e.g. while in app or command search)
    pub fn pause(&self) {
        todo!()
    }

    pub fn resume(&self) {
        todo!()
    }
}

impl Drop for StreamingRanker {
    fn drop(&mut self) {
        // Implementation: signal exit, wake the worker (state condvar and
        // StreamingIndex::wake_waiters), join.
    }
}

/// Top `n` items by score, best first; items scoring `None` are skipped.
/// Returns `(index, score)` pairs. Ports the `rank` template in
/// `src/ranker.h`, used for app and command search.
pub fn rank_top_n<T>(
    items: &[T],
    score: impl Fn(&T) -> Option<f32>,
    n: usize,
) -> Vec<(usize, f32)> {
    let _ = (items, score, n);
    todo!()
}
