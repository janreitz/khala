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
pub fn score(path: &[u8], query_lower: &[u8]) -> Option<f32> {
    let _ = (path, query_lower);
    todo!()
}
