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
//!
//! Deviations from the C++:
//! - The worker always sleeps on the index ([`StreamingIndex::wait_for_change`]),
//!   also once the scan is complete, so an index reload is picked up while
//!   idle. The C++ sleeps on its own condition variable after a complete
//!   scan and only notices a reload on the next request.
//! - Control calls (`update_*`, `pause`, `resume`, drop) change the request
//!   state under the state lock before notifying, so the paused wait can't
//!   miss a wake-up (the C++ sets atomics without the lock there).
//! - Parallelism comes from rayon's pool instead of spawning threads per
//!   call.

use crate::frecency::Boosts;
use crate::fuzzy;
use crate::index::{IndexSnapshot, StreamingIndex};
use crate::indexer::MAX_CHUNK_SIZE;
use crate::slot::LastWriterWins;
use rayon::prelude::*;
use std::cell::RefCell;
use std::cmp::{Ordering as CmpOrdering, Reverse};
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

/// One ranked file search result.
#[derive(Debug, Clone, PartialEq)]
pub struct FileResult {
    /// Raw path bytes, see [`crate::platform::path_bytes`]
    pub path: Vec<u8>,
    pub score: f32,
}

/// Which kinds of index entries file search finds
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kinds {
    #[default]
    All,
    Files,
    Dirs,
}

impl Kinds {
    #[inline(always)]
    fn admits(self, is_dir: bool) -> bool {
        match self {
            Kinds::All => true,
            Kinds::Files => !is_dir,
            Kinds::Dirs => is_dir,
        }
    }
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
    /// The kinds these results are limited to; like `query`, results for
    /// other kinds are stale
    pub kinds: Kinds,
    pub scan_complete: bool,
    pub total_files: usize,
    pub processed_chunks: usize,
    /// Number of matches overall, not just the ones in `results`
    pub total_matches: usize,
}

/// Called after each update is written, from the ranker's thread. Frontends
/// use it to wake their event loop (e.g. `egui::Context::request_repaint`).
pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// Keep at least this many top results, so scrolling doesn't require
/// re-ranking. The heap grows beyond this if more results are requested.
const RANKING_HEAP_CAPACITY: usize = 1024;

/// Refining fewer candidates than this runs on the calling thread: handing
/// work to the pool costs more than scoring them.
const PARALLEL_REFINE_THRESHOLD: usize = 4096;

const _: () = assert!(
    MAX_CHUNK_SIZE <= u16::MAX as usize + 1,
    "local chunk indices are stored as u16"
);

/// The request, written by the UI thread under `Shared::request`
#[derive(Debug, Default)]
struct Request {
    query: String,
    requested_count: usize,
    /// Frecency boosts added to the fuzzy scores, see [`StreamingRanker::set_boosts`]
    boosts: Option<Arc<Boosts>>,
    kinds: Kinds,
    active: bool,
    exit: bool,
    /// Set by every request change, cleared by the worker when it reads it
    changed: bool,
}

struct Shared {
    request: Mutex<Request>,
    /// Signalled when the request changes, for the paused worker
    request_changed: Condvar,
    /// Mirrors of `Request::{changed, active, exit}` that the worker can read
    /// while holding the index lock (in `wait_for_change`'s predicate)
    /// without taking the request lock.
    interrupt: AtomicBool,
    index: Arc<StreamingIndex>,
    options: RankerOptions,
}

/// How the ranker behaves, fixed at construction
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RankerOptions {
    /// The empty query matches every file, shallowest first (fewest path
    /// components, then shortest path), like `fd` lists a directory. Off,
    /// it matches nothing, as in the C++.
    pub empty_query_lists_all: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Request> {
        self.request.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Applies `f` to the request and wakes the worker wherever it sleeps.
    fn update(&self, f: impl FnOnce(&mut Request)) {
        {
            let mut request = self.lock();
            f(&mut request);
            request.changed = true;
            self.interrupt.store(true, Ordering::Release);
        }
        self.request_changed.notify_all();
        // The worker evaluates `interrupt` under the index lock;
        // wake_waiters takes that lock, so the store can't be missed.
        self.index.wake_waiters();
    }
}

/// Ranks the index on a worker thread and publishes results to a slot.
/// Dropping it stops and joins the worker promptly, also mid-scan.
pub struct StreamingRanker {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl StreamingRanker {
    pub fn new(
        index: Arc<StreamingIndex>,
        results: Arc<LastWriterWins<ResultUpdate>>,
        notify: Notify,
    ) -> Self {
        Self::with_options(index, results, notify, RankerOptions::default())
    }

    pub fn with_options(
        index: Arc<StreamingIndex>,
        results: Arc<LastWriterWins<ResultUpdate>>,
        notify: Notify,
        options: RankerOptions,
    ) -> Self {
        let shared = Arc::new(Shared {
            request: Mutex::new(Request {
                active: true,
                changed: true,
                ..Request::default()
            }),
            request_changed: Condvar::new(),
            interrupt: AtomicBool::new(true),
            index,
            options,
        });
        let worker = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("khala-ranker".into())
                .spawn(move || Worker::new(shared, results, notify).run())
                .expect("spawn ranker thread")
        };
        Self {
            shared,
            worker: Some(worker),
        }
    }

    /// `query` must already be lowercased ([`crate::fuzzy::lowercase_query`]).
    /// The empty query produces no results, unless
    /// [`RankerOptions::empty_query_lists_all`].
    pub fn update_query(&self, query: String) {
        self.shared.update(|r| r.query = query);
    }

    /// How many results the UI needs (visible rows plus look-ahead)
    pub fn update_requested_count(&self, count: usize) {
        self.shared.update(|r| r.requested_count = count);
    }

    /// Both at once, so the worker never sees one without the other
    pub fn update_request(&self, query: String, count: usize) {
        self.shared.update(|r| {
            r.query = query;
            r.requested_count = count;
        });
    }

    /// Adds frecency boosts to the scores of the paths they name, or stops
    /// (`None`). Cached results are scored again. With `None` (the default)
    /// the scores are exactly the fuzzy scores.
    ///
    /// A boosted path scores [`Boosts::apply`] for a typed query; for the
    /// empty query (with [`RankerOptions::empty_query_lists_all`]) the
    /// boosted paths come first, by boost, before all others.
    pub fn set_boosts(&self, boosts: Option<Arc<Boosts>>) {
        self.shared.update(|r| r.boosts = boosts);
    }

    /// Finds only files, only directories, or both. Cached matches are
    /// dropped when it changes.
    pub fn set_kinds(&self, kinds: Kinds) {
        self.shared.update(|r| r.kinds = kinds);
    }

    /// Stops producing updates (e.g. while in app or command search)
    pub fn pause(&self) {
        self.shared.update(|r| r.active = false);
    }

    pub fn resume(&self) {
        self.shared.update(|r| r.active = true);
    }
}

impl Drop for StreamingRanker {
    fn drop(&mut self) {
        self.shared.update(|r| r.exit = true);
        if let Some(worker) = self.worker.take() {
            // A panic in the worker has already been reported; don't double
            // panic while dropping.
            let _ = worker.join();
        }
    }
}

/// A match inside one chunk; the chunk is implied by where it's stored.
#[derive(Debug, Clone, Copy)]
struct ChunkMatch {
    local_idx: u16,
    score: f32,
}

type MatchesByChunk = Vec<Vec<ChunkMatch>>;

/// A match anywhere in the index, as kept in the top-results heap. Ordered
/// by score, then earlier in the index is better: equal scores keep a stable
/// order (the empty query with `empty_query_lists_all` ties a lot), and the
/// heap evicts the latest of the tied lowest ones.
#[derive(Debug, Clone, Copy)]
struct RankedMatch {
    chunk_idx: u32,
    local_idx: u16,
    score: f32,
}

impl PartialEq for RankedMatch {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == CmpOrdering::Equal
    }
}

impl Eq for RankedMatch {}

impl PartialOrd for RankedMatch {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedMatch {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.score
            .total_cmp(&other.score)
            .then_with(|| (other.chunk_idx, other.local_idx).cmp(&(self.chunk_idx, self.local_idx)))
    }
}

/// All matches of one query over the first `matches.len()` chunks of the
/// index, plus the best of them.
#[derive(Debug, Default)]
struct QueryState {
    query: String,
    matches: MatchesByChunk,
    match_count: usize,
    /// Min-heap of the best matches, at most `top_capacity` entries
    top: BinaryHeap<Reverse<RankedMatch>>,
    top_capacity: usize,
}

impl QueryState {
    fn new(query: String, top_capacity: usize) -> Self {
        Self {
            query,
            top_capacity,
            ..Self::default()
        }
    }

    fn push_top(&mut self, m: RankedMatch) {
        if self.top.len() < self.top_capacity {
            self.top.push(Reverse(m));
        } else if let Some(mut lowest) = self.top.peek_mut()
            && m > lowest.0
        {
            // Replace the lowest-scoring match; PeekMut restores the heap
            *lowest = Reverse(m);
        }
    }

    fn append(&mut self, matches: MatchesByChunk) {
        for chunk_matches in matches {
            let chunk_idx = u32::try_from(self.matches.len()).expect("chunk count fits u32");
            self.match_count += chunk_matches.len();
            for m in &chunk_matches {
                self.push_top(RankedMatch {
                    chunk_idx,
                    local_idx: m.local_idx,
                    score: m.score,
                });
            }
            self.matches.push(chunk_matches);
        }
    }

    /// Rebuilds the heap from the stored matches, after its capacity grew
    fn rebuild_top(&mut self) {
        self.top.clear();
        let matches = std::mem::take(&mut self.matches);
        for (chunk_idx, chunk_matches) in matches.iter().enumerate() {
            for m in chunk_matches {
                self.push_top(RankedMatch {
                    chunk_idx: chunk_idx as u32,
                    local_idx: m.local_idx,
                    score: m.score,
                });
            }
        }
        self.matches = matches;
    }
}

thread_local! {
    /// Scratch space for one chunk's matches, so each stored vector is
    /// allocated exactly once at its final size. Stored vectors live as long
    /// as their query state, so over-allocation would add up.
    static SCRATCH: RefCell<Vec<ChunkMatch>> = RefCell::new(Vec::with_capacity(MAX_CHUNK_SIZE));
}

/// The empty query's score: higher for fewer path components, then for a
/// shorter path. Exact in an `f32` (both terms stay far below 2^24).
fn shallowness(path: &[u8]) -> f32 {
    const MAX_LEN: usize = 4095;
    let depth = path
        .iter()
        .filter(|&&b| std::path::is_separator(char::from(b)))
        .count();
    let len = path.len().min(MAX_LEN);
    -((depth.min(MAX_LEN) * (MAX_LEN + 1) + len) as f32)
}

/// `score` with the frecency boost for `path`, if any
#[inline(always)]
fn boost(boosts: Option<&Boosts>, path: &[u8], score: f32) -> f32 {
    match boosts {
        Some(b) => b.apply(path, score),
        None => score,
    }
}

/// Collects `(local_idx, score)` matches into an exactly sized vector
fn collect_exact(f: impl FnOnce(&mut Vec<ChunkMatch>)) -> Vec<ChunkMatch> {
    SCRATCH.with_borrow_mut(|scratch| {
        scratch.clear();
        f(scratch);
        scratch.as_slice().to_vec()
    })
}

struct Worker {
    shared: Arc<Shared>,
    results: Arc<LastWriterWins<ResultUpdate>>,
    notify: Notify,

    /// One entry per query typed on the way to the current one: each
    /// entry's query is a prefix of the next one's, the last is current.
    /// Matching is monotonic under query extension, so a longer query only
    /// re-checks a prefix's matches; backspacing pops back to a known entry.
    /// The empty query is never a base (it matches nothing, or everything
    /// with [`RankerOptions::empty_query_lists_all`]).
    stack: Vec<QueryState>,
    requested_count: usize,
    /// The chunks the cached state refers to. When its generation changes,
    /// all cached state is dropped.
    snapshot: IndexSnapshot,
    last_update_complete: bool,
    /// The boosts the cached scores include
    boosts: Option<Arc<Boosts>>,
    /// The kinds all cached matches are
    kinds: Kinds,
}

/// Whether two boost settings are the same (the same `Arc`)
fn same_boosts(a: &Option<Arc<Boosts>>, b: &Option<Arc<Boosts>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

impl Worker {
    fn new(
        shared: Arc<Shared>,
        results: Arc<LastWriterWins<ResultUpdate>>,
        notify: Notify,
    ) -> Self {
        Self {
            shared,
            results,
            notify,
            stack: Vec::new(),
            requested_count: 0,
            snapshot: IndexSnapshot::default(),
            last_update_complete: false,
            boosts: None,
            kinds: Kinds::All,
        }
    }

    fn run(mut self) {
        loop {
            // Take the request; sleep while paused
            let request = {
                let mut request = self.shared.lock();
                while !request.active && !request.exit {
                    request = self
                        .shared
                        .request_changed
                        .wait(request)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                if request.exit {
                    return;
                }
                self.shared.interrupt.store(false, Ordering::Release);
                let changed = std::mem::take(&mut request.changed);
                changed.then(|| {
                    (
                        request.query.clone(),
                        request.requested_count,
                        request.boosts.clone(),
                        request.kinds,
                    )
                })
            };

            let mut changed = false;

            // Cached scores include the boosts: new boosts, new scores
            if let Some((_, _, boosts, _)) = &request
                && !same_boosts(boosts, &self.boosts)
            {
                self.boosts = boosts.clone();
                self.stack.clear();
                changed = true;
            }
            // Cached matches are of the old kinds
            if let Some(&(_, _, _, kinds)) = request.as_ref()
                && kinds != self.kinds
            {
                self.kinds = kinds;
                self.stack.clear();
                changed = true;
            }

            // Cached matches identify paths by chunk index, which is only
            // meaningful within one index generation
            let known_generation = self.snapshot.generation;
            self.shared.index.refresh(&mut self.snapshot);
            if self.snapshot.generation != known_generation {
                self.stack.clear();
                changed = true;
            }

            if let Some((query, count, _, _)) = request {
                self.requested_count = count;
                self.select_query(query);
                self.set_requested_count(count);
                changed = true;
            } else if self.stack.is_empty() {
                // After a generation change without a new request
                let query = self.shared.lock().query.clone();
                self.select_query(query);
                self.set_requested_count(self.requested_count);
            }

            // Extend the current query's matches to chunks indexed since
            let covered = self.current().matches.len();
            let available = self.snapshot.chunks.len();
            if covered < available {
                let query = self.current().query.clone();
                let matches = self.score_chunks(&query, covered, available);
                self.current_mut().append(matches);
                changed = true;
            }

            if changed || (self.snapshot.scan_complete && !self.last_update_complete) {
                self.report();
            }

            // Sleep until the index differs from our snapshot, or the
            // request changes
            let interrupt = &self.shared.interrupt;
            self.shared.index.wait_for_change(
                self.snapshot.chunks.len(),
                self.snapshot.generation,
                self.snapshot.scan_complete,
                &|| interrupt.load(Ordering::Acquire),
            );
        }
    }

    fn current(&self) -> &QueryState {
        self.stack
            .last()
            .expect("stack is never empty after select_query")
    }

    fn current_mut(&mut self) -> &mut QueryState {
        self.stack
            .last_mut()
            .expect("stack is never empty after select_query")
    }

    fn select_query(&mut self, query: String) {
        if query.is_empty() {
            // Nothing a typed query could build on is worth keeping
            self.stack.clear();
            self.stack
                .push(QueryState::new(query, RANKING_HEAP_CAPACITY));
            return;
        }

        // Keep only entries whose query is a prefix of the new one
        while self
            .stack
            .last()
            .is_some_and(|top| top.query.is_empty() || !query.starts_with(&top.query))
        {
            self.stack.pop();
        }
        if self.stack.last().is_some_and(|top| top.query == query) {
            return; // backspaced to (or resumed with) a known query
        }

        let mut next = QueryState::new(query, RANKING_HEAP_CAPACITY.max(self.requested_count));
        if let Some(base) = self.stack.last() {
            let refined = self.refine(base, &next.query);
            next.append(refined);
        }
        // Chunks the base didn't cover yet are scanned by the caller
        self.stack.push(next);
    }

    fn set_requested_count(&mut self, count: usize) {
        let state = self.current_mut();
        if count <= state.top_capacity {
            return;
        }
        // A full heap may have dropped matches the larger count needs. Grow
        // geometrically so scrolling doesn't re-rank on every step.
        let was_full = state.top.len() >= state.top_capacity;
        state.top_capacity = count.max(2 * state.top_capacity);
        if was_full {
            state.rebuild_top();
        }
    }

    fn score_chunks(&self, query: &str, first: usize, last: usize) -> MatchesByChunk {
        let boosts = self.boosts.as_deref();
        let kinds = self.kinds;
        if query.is_empty() {
            if self.shared.options.empty_query_lists_all {
                return self.snapshot.chunks[first..last]
                    .par_iter()
                    .map(|chunk| {
                        collect_exact(|out| {
                            for (i, path) in chunk.iter().enumerate() {
                                if !kinds.admits(chunk.is_dir(i)) {
                                    continue;
                                }
                                // Shallowness is negative, boosts positive:
                                // picks first, like a start page
                                let score = boosts
                                    .and_then(|b| b.get(path))
                                    .unwrap_or_else(|| shallowness(path));
                                out.push(ChunkMatch {
                                    local_idx: i as u16,
                                    score,
                                });
                            }
                        })
                    })
                    .collect();
            }
            // No results, but the chunks count as covered
            return vec![Vec::new(); last - first];
        }
        let q = query.as_bytes();
        // Every match is kept; the score only orders them. Filtering on the
        // score would break refinement, which relies on extending the query
        // only ever shrinking the match set.
        self.snapshot.chunks[first..last]
            .par_iter()
            .map(|chunk| {
                debug_assert!(chunk.len() <= MAX_CHUNK_SIZE);
                collect_exact(|out| {
                    for (i, path) in chunk.iter().enumerate() {
                        if !kinds.admits(chunk.is_dir(i)) {
                            continue;
                        }
                        if let Some(score) = fuzzy::score(path, q) {
                            out.push(ChunkMatch {
                                local_idx: i as u16,
                                score: boost(boosts, path, score),
                            });
                        }
                    }
                })
            })
            .collect()
    }

    fn refine(&self, base: &QueryState, query: &str) -> MatchesByChunk {
        let q = query.as_bytes();
        let boosts = self.boosts.as_deref();
        let refine_chunk = |(chunk_idx, candidates): (usize, &Vec<ChunkMatch>)| {
            if candidates.is_empty() {
                return Vec::new();
            }
            let chunk = &self.snapshot.chunks[chunk_idx];
            collect_exact(|out| {
                for c in candidates {
                    let path = chunk.get(usize::from(c.local_idx));
                    if let Some(score) = fuzzy::score(path, q) {
                        out.push(ChunkMatch {
                            local_idx: c.local_idx,
                            score: boost(boosts, path, score),
                        });
                    }
                }
            })
        };
        if base.match_count < PARALLEL_REFINE_THRESHOLD {
            base.matches.iter().enumerate().map(refine_chunk).collect()
        } else {
            base.matches
                .par_iter()
                .enumerate()
                .map(refine_chunk)
                .collect()
        }
    }

    fn report(&mut self) {
        let state = self.current();
        let n = self.requested_count.min(state.top.len());

        // Sort a copy: the heap has to stay intact for later chunks
        let mut best: Vec<RankedMatch> = state.top.iter().map(|r| r.0).collect();
        if n < best.len() {
            best.select_nth_unstable_by(n, |a, b| b.cmp(a));
            best.truncate(n);
        }
        best.sort_unstable_by(|a, b| b.cmp(a));

        let results = best
            .iter()
            .map(|m| FileResult {
                path: self.snapshot.chunks[m.chunk_idx as usize]
                    .get(usize::from(m.local_idx))
                    .to_vec(),
                score: m.score,
            })
            .collect();
        let update = ResultUpdate {
            results,
            query: state.query.clone(),
            kinds: self.kinds,
            scan_complete: self.snapshot.scan_complete
                && state.matches.len() == self.snapshot.chunks.len(),
            total_files: self.snapshot.total_files,
            processed_chunks: state.matches.len(),
            total_matches: state.match_count,
        };
        self.last_update_complete = update.scan_complete;
        self.results.write(update);
        (self.notify)();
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
    if n == 0 {
        return Vec::new();
    }
    let mut top: BinaryHeap<Reverse<(OrdF32, usize)>> = BinaryHeap::with_capacity(n + 1);
    for (i, item) in items.iter().enumerate() {
        let Some(s) = score(item) else { continue };
        if top.len() < n {
            top.push(Reverse((OrdF32(s), i)));
        } else if let Some(mut lowest) = top.peek_mut()
            && s > lowest.0.0.0
        {
            *lowest = Reverse((OrdF32(s), i));
        }
    }
    let mut out: Vec<(usize, f32)> = top.into_iter().map(|Reverse((s, i))| (i, s.0)).collect();
    // Best first; ties by original order, like a stable sort of the C++ heap
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    out
}

/// `f32` ordered by `total_cmp`, consistently across all comparison traits
#[derive(Debug, Clone, Copy)]
struct OrdF32(f32);

impl PartialEq for OrdF32 {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == CmpOrdering::Equal
    }
}

impl Eq for OrdF32 {}

impl PartialOrd for OrdF32 {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrdF32 {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.0.total_cmp(&other.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rank_top_n_orders_and_skips() {
        let items = [3.0, -1.0, 7.0, f32::NAN, 5.0, 7.0];
        let ranked = rank_top_n(&items, |&x| if x.is_nan() { None } else { Some(x) }, 3);
        assert_eq!(ranked, vec![(2, 7.0), (5, 7.0), (4, 5.0)]);
        assert!(rank_top_n(&items, |&x| Some(x), 0).is_empty());
        assert_eq!(rank_top_n(&items[..2], |&x| Some(x), 10).len(), 2);
    }
}
