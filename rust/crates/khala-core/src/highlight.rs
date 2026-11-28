//! Which characters of a displayed result to highlight for a query.
//!
//! Ports `fuzzy_match_optimal` from `src/fuzzy.cpp`, which the C++ UI uses
//! for highlighting titles and descriptions. Must agree with the C++ on the
//! golden data in `rust/goldens/highlight/`, unless Phase 1B replaces the
//! scorer, in which case highlighting follows the new scorer's alignment.

/// Byte positions in `text` matched by `query_lower` (lowercased with
/// [`crate::fuzzy::lowercase_query`]), ascending. Empty if it doesn't match.
pub fn match_positions(text: &[u8], query_lower: &[u8]) -> Vec<usize> {
    let _ = (text, query_lower);
    todo!()
}
