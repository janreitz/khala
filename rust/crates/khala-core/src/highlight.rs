//! Which characters of a displayed result to highlight for a query.
//!
//! Ports `fuzzy_match_optimal` from `src/fuzzy.cpp`, which the C++ UI uses
//! for highlighting titles and descriptions. Must agree with the C++ on the
//! golden data in `rust/goldens/highlight/`, unless Phase 1B replaces the
//! scorer, in which case highlighting follows the new scorer's alignment.

use crate::fuzzy;

/// Byte positions in `text` matched by `query_lower` (lowercased with
/// [`crate::fuzzy::lowercase_query`]), ascending. Empty if it doesn't match.
pub fn match_positions(text: &[u8], query_lower: &[u8]) -> Vec<usize> {
    match_positions_with::<{ cfg!(windows) }>(text, query_lower)
}

/// Like the scorer in [`crate::fuzzy`], tries up to this many start positions.
const MAX_CANDIDATES: usize = 8;

fn match_positions_with<const BACKSLASH: bool>(text: &[u8], query: &[u8]) -> Vec<usize> {
    let Some(&first) = query.first() else {
        return Vec::new();
    };
    if text.len() < query.len() {
        return Vec::new();
    }
    let fname = fuzzy::filename_start::<BACKSLASH>(text);

    let mut best: Option<(f32, Vec<usize>)> = None;
    let mut tried = 0;
    for (i, b) in text.iter().enumerate() {
        if tried >= MAX_CANDIDATES {
            break;
        }
        if b.to_ascii_lowercase() != first {
            continue;
        }
        if i == fname || fuzzy::is_word_start::<BACKSLASH>(text, i) || tried < 3 {
            if let Some((s, positions)) = align_from::<BACKSLASH>(text, query, fname, i)
                && best.as_ref().is_none_or(|(b, _)| s > *b)
            {
                best = Some((s, positions));
            }
            tried += 1;
        }
    }
    best.map(|(_, p)| p).unwrap_or_default()
}

/// Greedy alignment of `query` starting at `text[start]`, with its score.
fn align_from<const BACKSLASH: bool>(
    text: &[u8],
    query: &[u8],
    fname: usize,
    start: usize,
) -> Option<(f32, Vec<usize>)> {
    let mut positions = Vec::with_capacity(query.len());
    let mut qi = 0;
    // The C++ starts `last` at SIZE_MAX and tests `last + 1 == i`, so a match
    // at index 0 counts as consecutive with a phantom predecessor. Kept so
    // the chosen alignment stays identical to the C++ (golden data).
    let mut last = usize::MAX;
    let mut score = 0.0f32;
    let mut consecutive = 0u32;
    let mut is_filename_prefix = true;
    let mut all_in_filename = true;

    for i in start..text.len() {
        if text.len() - i < query.len() - qi {
            return None;
        }
        if text[i].to_ascii_lowercase() != query[qi] {
            continue;
        }
        positions.push(i);
        if last.wrapping_add(1) == i {
            consecutive += 1;
            score += 1.0 + (consecutive + 1) as f32;
        } else {
            if last != usize::MAX {
                score += 1.0 - (i - last - 1) as f32 * 0.5;
            } else {
                score += 1.0;
            }
            consecutive = 0;
        }
        if i == 0 || i == fname {
            score += 5.0;
        } else if fuzzy::is_word_start::<BACKSLASH>(text, i) {
            score += 3.0;
        }
        if i < fname {
            all_in_filename = false;
            is_filename_prefix = false;
        } else if i != fname + qi {
            is_filename_prefix = false;
        }
        last = i;
        qi += 1;
        if qi == query.len() {
            break;
        }
    }
    if qi < query.len() {
        return None;
    }
    if all_in_filename {
        score += 10.0;
        if is_filename_prefix {
            score += 15.0;
            let fname_len = text.len() - fname;
            if query.len() == fname_len
                || (query.len() < fname_len && text[fname + query.len()] == b'.')
            {
                score += 20.0;
            }
        }
    }
    Some((score, positions))
}
