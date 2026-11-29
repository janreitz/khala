//! StreamingRanker tests: port of `src/ranker_test.cpp`, plus the Rust
//! deviations (reload noticed while idle) and wake-up/shutdown stress.
//!
//! Every result is checked against a brute-force scan of the whole corpus:
//! match count, top scores, each path really having its reported score, no
//! duplicates, descending order.

use khala_core::frecency::Boosts;
use khala_core::fuzzy;
use khala_core::index::StreamingIndex;
use khala_core::indexer::MAX_CHUNK_SIZE;
use khala_core::packed::PackedStrings;
use khala_core::ranker::{RankerOptions, ResultUpdate, StreamingRanker};
use khala_core::slot::LastWriterWins;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);

/// Small deterministic PRNG (splitmix64), so tests need no dependency
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Unique synthetic paths, like `make_corpus` in the C++ test
fn make_corpus(count: usize, seed: u64) -> Vec<String> {
    const SEGMENTS: &[&str] = &[
        "home",
        "user",
        "projects",
        "khala",
        "src",
        "util",
        "main",
        "include",
        "build",
        "docs",
        "Readme",
        "CMake",
        "lib",
        "test_data",
        "assets",
        "fonts",
        "Makefile",
        "config",
        "notes",
        "archive",
        "2024",
        "photos",
        "my-app",
        "SrcUtil",
        "a",
        "zz",
        "backup~",
        "[old]",
        "x.y.z",
        "LICENSE",
    ];
    const EXTENSIONS: &[&str] = &["", ".cpp", ".h", ".txt", ".md", ".json", ".tar.gz", ".ini"];
    let mut rng = Rng(seed);
    let mut seen = HashSet::new();
    let mut paths = Vec::with_capacity(count);
    while paths.len() < count {
        let mut path = String::new();
        for _ in 0..2 + rng.below(6) {
            path.push('/');
            path.push_str(SEGMENTS[rng.below(SEGMENTS.len())]);
        }
        path.push_str(EXTENSIONS[rng.below(EXTENSIONS.len())]);
        if seen.insert(path.clone()) {
            paths.push(path);
        }
    }
    paths
}

/// Adds `paths[first..last]` in chunks of random size (all <= MAX_CHUNK_SIZE)
fn add_chunks(index: &StreamingIndex, paths: &[String], first: usize, last: usize, seed: u64) {
    let mut rng = Rng(seed);
    let mut i = first;
    while i < last {
        let size = (last - i).min(1 + rng.below(MAX_CHUNK_SIZE));
        let mut chunk = PackedStrings::new();
        for p in &paths[i..i + size] {
            chunk.push(p.as_bytes());
        }
        index.add_chunk(chunk);
        i += size;
    }
}

struct Reference {
    match_count: usize,
    /// Descending
    top_scores: Vec<f32>,
}

fn brute_force(paths: &[String], query: &str, n: usize) -> Reference {
    if query.is_empty() {
        return Reference {
            match_count: 0,
            top_scores: Vec::new(),
        };
    }
    let mut scores: Vec<f32> = paths
        .iter()
        .filter_map(|p| fuzzy::score(p.as_bytes(), query.as_bytes()))
        .collect();
    let match_count = scores.len();
    scores.sort_by(|a, b| b.total_cmp(a));
    scores.truncate(n);
    Reference {
        match_count,
        top_scores: scores,
    }
}

fn expect_matches_reference(
    update: &ResultUpdate,
    paths: &[String],
    query: &str,
    n: usize,
    ctx: &str,
) {
    let where_ = format!("{ctx} '{query}' n={n}");
    let reference = brute_force(paths, query, n);
    assert_eq!(
        update.total_matches, reference.match_count,
        "{where_}: match count"
    );
    let mut seen = HashSet::new();
    for r in &update.results {
        // Catches stale or out-of-range indices: the path must really have
        // the score reported for it
        assert_eq!(
            fuzzy::score(&r.path, query.as_bytes()),
            Some(r.score),
            "{where_}: score of {}",
            String::from_utf8_lossy(&r.path)
        );
        assert!(seen.insert(r.path.clone()), "{where_}: duplicate result");
    }
    let scores: Vec<f32> = update.results.iter().map(|r| r.score).collect();
    assert!(
        scores.windows(2).all(|w| w[0] >= w[1]),
        "{where_}: not sorted descending"
    );
    assert_eq!(
        scores, reference.top_scores,
        "{where_}: top scores differ from a full scan"
    );
}

struct Driver {
    ranker: StreamingRanker,
    slot: Arc<LastWriterWins<ResultUpdate>>,
    updates: Receiver<()>,
}

impl Driver {
    fn new(index: Arc<StreamingIndex>) -> Self {
        Self::with_options(index, RankerOptions::default())
    }

    fn with_options(index: Arc<StreamingIndex>, options: RankerOptions) -> Self {
        let slot = Arc::new(LastWriterWins::new());
        let (tx, rx) = channel();
        let tx = std::sync::Mutex::new(tx);
        let ranker = StreamingRanker::with_options(
            index,
            slot.clone(),
            Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            }),
            options,
        );
        Self {
            ranker,
            slot,
            updates: rx,
        }
    }

    /// Requests `query` and waits for a complete update with `n` results (or
    /// all matches if fewer), or one accepted by `done`.
    fn request(
        &self,
        query: &str,
        n: usize,
        done: Option<&dyn Fn(&ResultUpdate) -> bool>,
    ) -> ResultUpdate {
        while self.slot.take().is_some() {}
        self.ranker.update_request(query.to_string(), n);
        self.wait_for(query, n, done)
    }

    fn wait_for(
        &self,
        query: &str,
        n: usize,
        done: Option<&dyn Fn(&ResultUpdate) -> bool>,
    ) -> ResultUpdate {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(u) = self.slot.take()
                && u.query == query
                && match done {
                    Some(f) => f(&u),
                    // Also checks the count, so an update computed just
                    // before the request arrived isn't mistaken for the answer
                    None => u.scan_complete && u.results.len() == n.min(u.total_matches),
                }
            {
                return u;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.updates.recv_timeout(left) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => {
                    panic!("no result for '{query}' within {TIMEOUT:?}")
                }
                Err(RecvTimeoutError::Disconnected) => panic!("ranker gone"),
            }
        }
    }
}

#[test]
fn typing_sessions() {
    let paths = make_corpus(20_000, 1);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &paths, 0, paths.len(), 11);
    index.mark_scan_complete();

    let driver = Driver::new(index);
    let sessions: &[&[&str]] = &[
        // Typing, backspacing, then diverging from a shared prefix
        &[
            "s", "sr", "src", "src/", "src/u", "src/ut", "src/uti", "src/util", "src/uti",
            "src/ut", "src/u", "src/m", "src/ma", "src/mai",
        ],
        // Pasting whole queries, and the empty query in between
        &["", "cmake", "cmakelists", "", "readme.md"],
        // Divergent edit, then extension of the new branch
        &["k", "kh", "kha", "khala", "kh", "kx", "kxz"],
        // A query with no matches, refined further, then backspaced
        &["zzzzq", "zzzzqa", "zzzzq", "zzzz", "zz"],
        // Punctuation
        &["~", "[", "[o", "{"],
    ];
    for session in sessions {
        for query in *session {
            let update = driver.request(query, 40, None);
            expect_matches_reference(&update, &paths, query, 40, "typing");
        }
    }
}

/// Refinement covers only the chunks its base had seen; later chunks must
/// still be scanned in full, also after backspacing to an older entry.
#[test]
fn refinement_while_indexing() {
    let paths = make_corpus(20_000, 2);
    let half = paths.len() / 2;
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &paths, 0, half, 21);
    let first_half_chunks = index.available_chunks();

    let driver = Driver::new(index.clone());
    let at_first_half = |u: &ResultUpdate| u.processed_chunks == first_half_chunks;
    driver.request("s", 40, Some(&at_first_half));
    driver.request("sr", 40, Some(&at_first_half)); // refined over the first half

    add_chunks(&index, &paths, half, paths.len(), 22);
    index.mark_scan_complete();

    let sr = driver.wait_for("sr", 40, None);
    expect_matches_reference(&sr, &paths, "sr", 40, "while indexing");
    // "s" was cached before the second half existed
    let s = driver.request("s", 40, None);
    expect_matches_reference(&s, &paths, "s", 40, "backspace after indexing");
    let src = driver.request("src", 40, None);
    expect_matches_reference(&src, &paths, "src", 40, "extend after indexing");
}

/// Scrolling past the top-results heap rebuilds it from the stored matches.
#[test]
fn scroll_past_heap() {
    let paths = make_corpus(20_000, 3);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &paths, 0, paths.len(), 31);
    index.mark_scan_complete();

    let driver = Driver::new(index);
    for n in [40, 1024, 1025, 3000, 3001, 40] {
        let update = driver.request("a", n, None);
        expect_matches_reference(&update, &paths, "a", n, "scroll");
    }
    // A refinement created after scrolling honours the larger count too
    let update = driver.request("am", 3001, None);
    expect_matches_reference(&update, &paths, "am", 3001, "scroll then refine");
}

#[test]
fn empty_query_lists_all_shallowest_first() {
    let paths = make_corpus(20_000, 4);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &paths, 0, paths.len(), 41);
    index.mark_scan_complete();

    // Fewest components, then shortest; ties in index (insertion) order
    let mut expected = paths.clone();
    expected.sort_by_key(|p| (p.matches('/').count(), p.len()));

    let driver = Driver::with_options(
        index,
        RankerOptions {
            empty_query_lists_all: true,
        },
    );
    // Also past the heap's initial capacity
    for n in [40, 1024, 1025, 3001] {
        let update = driver.request("", n, None);
        assert_eq!(update.total_matches, paths.len());
        let got: Vec<&str> = update
            .results
            .iter()
            .map(|r| std::str::from_utf8(&r.path).unwrap())
            .collect();
        assert_eq!(got, expected[..n], "n = {n}");
    }
    // Typed queries don't build on the empty one
    for query in ["s", "sr", "src", "", "readme"] {
        let update = driver.request(query, 50, None);
        if query.is_empty() {
            assert_eq!(update.total_matches, paths.len());
        } else {
            expect_matches_reference(&update, &paths, query, 50, "after empty");
        }
    }
}

/// After a reload, cached chunk indices refer to different chunks; extending
/// or revisiting a cached query must not reuse them.
#[test]
fn index_reload_while_idle() {
    let before = make_corpus(20_000, 4);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &before, 0, before.len(), 41);
    index.mark_scan_complete();

    let driver = Driver::new(index.clone());
    driver.request("s", 40, None);
    driver.request("sr", 40, None);

    // Fewer, smaller chunks, so stale local indices would be out of range
    let after = make_corpus(3000, 5);
    index.clear();
    add_chunks(&index, &after, 0, after.len(), 42);
    index.mark_scan_complete();

    let src = driver.request("src", 40, None);
    expect_matches_reference(&src, &after, "src", 40, "extend after reload");
    let s = driver.request("s", 40, None);
    expect_matches_reference(&s, &after, "s", 40, "backspace after reload");
}

/// A reload while the ranker waits for more chunks must wake it up.
#[test]
fn index_reload_mid_scan() {
    let before = make_corpus(20_000, 6);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &before, 0, before.len(), 61);
    let chunks_before = index.available_chunks();

    let driver = Driver::new(index.clone());
    driver.request(
        "s",
        40,
        Some(&|u: &ResultUpdate| u.processed_chunks == chunks_before),
    );

    let after = make_corpus(2000, 7);
    index.clear();
    add_chunks(&index, &after, 0, after.len(), 62);
    index.mark_scan_complete();

    let s = driver.wait_for("s", 40, None);
    expect_matches_reference(&s, &after, "s", 40, "reload mid scan");
}

/// Deviation from the C++: a reload after the scan completed is picked up
/// without a new request (the C++ ranker sleeps until the next request).
#[test]
fn reload_after_complete_scan_is_noticed_without_request() {
    let before = make_corpus(5000, 8);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &before, 0, before.len(), 81);
    index.mark_scan_complete();

    let driver = Driver::new(index.clone());
    driver.request("src", 40, None);

    let after = make_corpus(1500, 9);
    index.clear();
    add_chunks(&index, &after, 0, after.len(), 82);
    index.mark_scan_complete();

    // No request: the ranker must notice the new generation by itself
    let update = driver.wait_for("src", 40, None);
    expect_matches_reference(&update, &after, "src", 40, "reload while idle, no request");
}

#[test]
fn pause_stops_updates_and_resume_continues() {
    let paths = make_corpus(5000, 10);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &paths, 0, 2500, 101);

    let driver = Driver::new(index.clone());
    driver.request(
        "a",
        40,
        Some(&|u: &ResultUpdate| u.processed_chunks == index.available_chunks()),
    );
    driver.ranker.pause();
    // Let the worker reach the paused state, then drain
    std::thread::sleep(Duration::from_millis(50));
    while driver.slot.take().is_some() {}

    add_chunks(&index, &paths, 2500, paths.len(), 102);
    index.mark_scan_complete();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!driver.slot.has_value(), "paused ranker produced an update");

    driver.ranker.resume();
    let update = driver.wait_for("a", 40, None);
    expect_matches_reference(&update, &paths, "a", 40, "after resume");
}

/// Many rapid request changes while chunks stream in: no hang, no lost
/// wake-up, and the final answer is right.
#[test]
fn stress_requests_during_indexing() {
    let paths = make_corpus(30_000, 11);
    let queries = [
        "s", "sr", "src", "", "m", "ma", "mak", "ma", "a", "zz", "readme",
    ];
    for round in 0..5u64 {
        let index = Arc::new(StreamingIndex::new());
        let driver = Driver::new(index.clone());
        let producer = {
            let index = index.clone();
            let paths = paths.clone();
            std::thread::spawn(move || {
                let step = paths.len() / 10;
                for i in 0..10 {
                    add_chunks(
                        &index,
                        &paths,
                        i * step,
                        (i + 1) * step,
                        round * 100 + i as u64,
                    );
                    std::thread::yield_now();
                }
                index.mark_scan_complete();
            })
        };
        let mut rng = Rng(round);
        for _ in 0..200 {
            match rng.below(5) {
                0 => driver.ranker.pause(),
                1 => driver.ranker.resume(),
                2 => driver.ranker.update_requested_count(1 + rng.below(2000)),
                _ => driver
                    .ranker
                    .update_query(queries[rng.below(queries.len())].to_string()),
            }
        }
        producer.join().unwrap();
        driver.ranker.resume();
        let update = driver.request("src", 40, None);
        expect_matches_reference(&update, &paths, "src", 40, "after stress");
    }
}

/// Dropping the ranker mid-scan returns promptly instead of waiting for the
/// scan to complete (it never does here).
#[test]
fn drop_mid_scan_is_prompt() {
    let paths = make_corpus(5000, 12);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &paths, 0, paths.len(), 121);
    // Never marked complete: the worker sleeps waiting for more chunks
    let driver = Driver::new(index);
    driver.request(
        "a",
        40,
        Some(&|u: &ResultUpdate| u.processed_chunks > 0 && !u.scan_complete),
    );
    let start = Instant::now();
    drop(driver);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "drop took {:?}",
        start.elapsed()
    );
}

fn boosts(entries: &[(&str, f32)]) -> Arc<Boosts> {
    Arc::new(Boosts::new(entries.iter().map(|(k, b)| (k.as_bytes(), *b))).unwrap())
}

#[test]
fn frecency_boost_lifts_picked_paths() {
    let paths = make_corpus(20_000, 3);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &paths, 0, paths.len(), 13);
    index.mark_scan_complete();
    let driver = Driver::new(index);

    let query = "config";
    let plain = driver.request(query, 50, None);
    expect_matches_reference(&plain, &paths, query, 50, "plain");
    let top = plain.results[0].clone();
    // A weak match: far below the first
    let weak = paths
        .iter()
        .filter_map(|p| Some((p, fuzzy::score(p.as_bytes(), query.as_bytes())?)))
        .find(|(_, s)| *s < top.score - 40.0)
        .map(|(p, s)| (p.clone(), s))
        .expect("a weak match");
    let tenth = plain.results[9].clone();
    let tenth_path = String::from_utf8(tenth.path.clone()).unwrap();

    driver.ranker.set_boosts(Some(boosts(&[
        (tenth_path.as_str(), 20.0),
        (weak.0.as_str(), 30.0),
        ("/not/in/the/index", 30.0),
    ])));
    let boosted = driver.request(query, 50, None);
    assert_eq!(boosted.total_matches, plain.total_matches);
    let rank_of = |u: &ResultUpdate, p: &[u8]| u.results.iter().position(|r| r.path == p);
    let new_rank = rank_of(&boosted, &tenth.path).unwrap();
    assert!(new_rank < 9, "boosted to {new_rank}");
    assert_eq!(boosted.results[new_rank].score, tenth.score + 20.0);
    // A much better text match still wins over a boosted weak one
    let top_rank = rank_of(&boosted, &top.path).unwrap();
    assert!(top_rank <= 1, "{top_rank}");
    let weak_rank = rank_of(&boosted, weak.0.as_bytes());
    assert!(weak_rank.is_none_or(|r| r > top_rank && boosted.results[r].score == weak.1 + 30.0));

    // Refinement keeps the boost
    let refined = driver.request("configi", 50, None);
    if let Some(r) = rank_of(&refined, &tenth.path) {
        assert_eq!(
            refined.results[r].score,
            fuzzy::score(&tenth.path, b"configi").unwrap() + 20.0
        );
    }

    // Removing the boosts restores the exact plain ranking
    driver.ranker.set_boosts(None);
    let again = driver.request(query, 50, None);
    assert_eq!(again.results, plain.results);
}

#[test]
fn boosts_for_unknown_paths_change_nothing() {
    let paths = make_corpus(5_000, 4);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &paths, 0, paths.len(), 14);
    index.mark_scan_complete();
    let driver = Driver::new(index);
    let plain: Vec<_> = ["s", "src", "readme"]
        .iter()
        .map(|q| driver.request(q, 100, None).results)
        .collect();
    driver
        .ranker
        .set_boosts(Some(boosts(&[("/nowhere/src/readme", 30.0)])));
    for (q, expected) in ["s", "src", "readme"].iter().zip(&plain) {
        assert_eq!(&driver.request(q, 100, None).results, expected, "{q}");
    }
}

#[test]
fn empty_query_lists_picks_first() {
    let paths = make_corpus(3_000, 5);
    let index = Arc::new(StreamingIndex::new());
    add_chunks(&index, &paths, 0, paths.len(), 15);
    index.mark_scan_complete();
    let driver = Driver::with_options(
        index,
        RankerOptions {
            empty_query_lists_all: true,
        },
    );
    let plain = driver.request("", 20, None);
    let (a, b) = (&paths[2000], &paths[100]);
    driver
        .ranker
        .set_boosts(Some(boosts(&[(a.as_str(), 5.0), (b.as_str(), 9.0)])));
    let boosted = driver.request("", 20, None);
    assert_eq!(boosted.results[0].path, b.as_bytes());
    assert_eq!(boosted.results[1].path, a.as_bytes());
    let rest: Vec<_> = plain
        .results
        .iter()
        .filter(|r| r.path != a.as_bytes() && r.path != b.as_bytes())
        .take(18)
        .collect();
    assert_eq!(boosted.results[2..].iter().collect::<Vec<_>>(), rest);
}

#[test]
fn kinds_limit_results_to_files_or_dirs() {
    use khala_core::ranker::Kinds;
    let paths = make_corpus(5_000, 5);
    // Every third path is a directory
    let is_dir = |i: usize| i % 3 == 0;
    let index = Arc::new(StreamingIndex::new());
    for (c, block) in paths.chunks(700).enumerate() {
        let mut chunk = PackedStrings::new();
        for (j, p) in block.iter().enumerate() {
            chunk.push_entry(p.as_bytes(), is_dir(c * 700 + j));
        }
        index.add_chunk(chunk);
    }
    index.mark_scan_complete();
    let driver = Driver::new(index);
    let n = 30;
    for query in ["s", "src", "src/u", "sr"] {
        for kinds in [Kinds::Dirs, Kinds::Files, Kinds::All] {
            while driver.slot.take().is_some() {}
            driver.ranker.set_kinds(kinds);
            let update = driver.request(
                query,
                n,
                Some(&|u: &ResultUpdate| u.kinds == kinds && u.scan_complete),
            );
            let wanted: Vec<&String> = paths
                .iter()
                .enumerate()
                .filter(|&(i, _)| match kinds {
                    Kinds::All => true,
                    Kinds::Files => !is_dir(i),
                    Kinds::Dirs => is_dir(i),
                })
                .map(|(_, p)| p)
                .collect();
            let mut scores: Vec<f32> = wanted
                .iter()
                .filter_map(|p| fuzzy::score(p.as_bytes(), query.as_bytes()))
                .collect();
            assert_eq!(update.total_matches, scores.len(), "{query} {kinds:?}");
            scores.sort_by(|a, b| b.total_cmp(a));
            scores.truncate(n);
            let got: Vec<f32> = update.results.iter().map(|r| r.score).collect();
            assert_eq!(got, scores, "{query} {kinds:?}");
            for r in &update.results {
                let i = paths.iter().position(|p| p.as_bytes() == r.path).unwrap();
                assert!(kinds != Kinds::Dirs || is_dir(i));
                assert!(kinds != Kinds::Files || !is_dir(i));
            }
        }
    }
}
