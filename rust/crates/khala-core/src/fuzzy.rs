//! Fuzzy scoring of paths against a query.
//!
//! Ports `fuzzy_score_5_simd` from `src/fuzzy.cpp` (the scorer the C++ ranker
//! uses), or replaces it with `nucleo-matcher`: Phase 1B decides between the
//! two by benchmark, then by match quality.
//!
//! Contract, whatever the implementation:
//! - `query_lower` is already lowercased with [`lowercase_query`].
//! - A path matches iff `query_lower` is a subsequence of the path, compared
//!   ASCII-case-insensitively. This decision must agree exactly with the C++
//!   (golden data in `rust/goldens/fuzzy/`).
//! - Monotonic under query extension: if `q + c` matches a path, `q` matches
//!   it too. The ranker's incremental refinement relies on this.
//! - Scores only order matches; they may be negative and have no threshold.
//!   They may differ from the C++.
//! - The empty query matches everything.
//!
//! Deviation: on Windows, `\` also counts as a path separator for finding the
//! filename. The C++ only looks for `/`, so its filename bonuses never apply
//! to Windows paths.

/// Lowercases a query the way paths are compared: ASCII only, like the C++
/// `to_lower` (`std::tolower` in the C locale). Non-ASCII bytes are kept.
pub fn lowercase_query(query: &str) -> Vec<u8> {
    query.bytes().map(|b| b.to_ascii_lowercase()).collect()
}

/// Returns the match score of `path` for `query_lower`, or `None` if it
/// doesn't match. See the module docs for the contract.
#[inline]
pub fn score(path: &[u8], query_lower: &[u8]) -> Option<f32> {
    score_with::<{ cfg!(windows) }, true>(path, query_lower)
}

/// Whether a byte before a match makes it the start of a word.
#[inline(always)]
fn is_separator_before<const BACKSLASH: bool>(prev: u8) -> bool {
    matches!(prev, b'/' | b'_' | b'-' | b'.' | b' ') || (BACKSLASH && prev == b'\\')
}

/// Index of the first byte of the filename: just after the last separator,
/// or 0 if there is none.
#[inline(always)]
pub(crate) fn filename_start<const BACKSLASH: bool>(path: &[u8]) -> usize {
    let last = if BACKSLASH {
        memchr::memrchr2(b'/', b'\\', path)
    } else {
        memchr::memrchr(b'/', path)
    };
    last.map_or(0, |i| i + 1)
}

/// Whether a match at `path[idx]` starts a word: after a separator, or a
/// lowercase-to-uppercase transition (camelCase).
#[inline(always)]
pub(crate) fn is_word_start<const BACKSLASH: bool>(path: &[u8], idx: usize) -> bool {
    let Some(prev) = idx.checked_sub(1).map(|i| path[i]) else {
        return true;
    };
    is_separator_before::<BACKSLASH>(prev)
        || (prev.is_ascii_lowercase() && path[idx].is_ascii_uppercase())
}

/// First index `>= from` where `hay` has `lo` or `up`.
#[inline(always)]
fn find_ci<const MEMCHR: bool>(hay: &[u8], from: usize, lo: u8, up: u8) -> Option<usize> {
    let tail = &hay[from..];
    let found = if MEMCHR {
        // Matches are usually close (dense queries), so look at the first
        // few bytes directly and only then pay for the vectorized search.
        const HEAD: usize = 8;
        let head = &tail[..tail.len().min(HEAD)];
        // `lo ^ up` is 0x20 for letters and 0 otherwise: one compare for both cases.
        let mask = lo ^ up;
        match head.iter().position(|&b| (b | mask) == lo) {
            Some(i) => Some(i),
            None if tail.len() <= HEAD => None,
            None => memchr::memchr2(lo, up, &tail[HEAD..]).map(|i| i + HEAD),
        }
    } else {
        tail.iter().position(|&b| b == lo || b == up)
    };
    found.map(|i| i + from)
}

#[inline(always)]
fn upper_of(lo: u8) -> u8 {
    lo.to_ascii_uppercase()
}

/// Maximum number of start positions tried (like the C++).
const MAX_CANDIDATES: usize = 8;

/// The implementation behind [`score`], with the Windows separator rule and
/// the search primitive selectable so tests and benchmarks can exercise them
/// on every platform.
#[doc(hidden)]
pub fn score_with<const BACKSLASH: bool, const MEMCHR: bool>(
    path: &[u8],
    query: &[u8],
) -> Option<f32> {
    let Some((&first, rest)) = query.split_first() else {
        return Some(1.0);
    };
    if path.len() < query.len() {
        return None;
    }
    let first_up = upper_of(first);

    // The match decision: greedy leftmost subsequence search. If the leftmost
    // start doesn't complete, no later start does, so most non-matching paths
    // are rejected here, before the filename is located or anything scored.
    let first_idx = find_ci::<MEMCHR>(path, 0, first, first_up)?;
    let mut at = first_idx + 1;
    for &q in rest {
        at = find_ci::<MEMCHR>(path, at, q, upper_of(q))? + 1;
    }

    let fname = filename_start::<BACKSLASH>(path);
    let mut best: Option<f32> = None;
    let mut tried = 0;
    let mut start = Some(first_idx);
    while let Some(idx) = start {
        if tried >= MAX_CANDIDATES {
            break;
        }
        // Always try word starts; limit the other candidates.
        if tried < 3 || idx == fname || is_word_start::<BACKSLASH>(path, idx) {
            if let Some(s) = score_from::<BACKSLASH, MEMCHR>(path, query, fname, idx)
                && best.is_none_or(|b| s > b)
            {
                best = Some(s);
            }
            tried += 1;
        }
        start = find_ci::<MEMCHR>(path, idx + 1, first, first_up);
    }
    best
}

/// Scores the greedy alignment of `query` that starts at `path[start]`
/// (which must match `query[0]`). `None` if the query doesn't fit.
#[inline(always)]
fn score_from<const BACKSLASH: bool, const MEMCHR: bool>(
    path: &[u8],
    query: &[u8],
    fname: usize,
    start: usize,
) -> Option<f32> {
    let mut score = 0.0f32;
    let mut last: Option<usize> = None;
    let mut consecutive = 0u32;
    let mut is_filename_prefix = true;
    let mut all_in_filename = true;
    let mut from = start;

    for (qi, &q) in query.iter().enumerate() {
        // The first query byte is known to match at `start`.
        let idx = if qi == 0 {
            start
        } else {
            find_ci::<MEMCHR>(path, from, q, upper_of(q))?
        };
        if path.len() - idx < query.len() - qi {
            return None;
        }
        match last {
            Some(l) if l + 1 == idx => {
                consecutive += 1;
                score += 1.0 + (consecutive + 1) as f32;
            }
            Some(l) => {
                score += 1.0 - (idx - l - 1) as f32 * 0.5;
                consecutive = 0;
            }
            None => score += 1.0,
        }
        if idx == 0 || idx == fname {
            score += 5.0;
        } else if is_word_start::<BACKSLASH>(path, idx) {
            score += 3.0;
        }
        if idx < fname {
            all_in_filename = false;
            is_filename_prefix = false;
        } else if idx != fname + qi {
            is_filename_prefix = false;
        }
        last = Some(idx);
        from = idx + 1;
    }

    if all_in_filename {
        score += 10.0;
        if is_filename_prefix {
            score += 15.0;
            let fname_len = path.len() - fname;
            if query.len() == fname_len
                || (query.len() < fname_len && path[fname + query.len()] == b'.')
            {
                score += 20.0;
            }
        }
    }
    Some(score - path.len() as f32 * 0.02)
}
