//! Splits text into highlighted and plain runs from match byte positions
//! (the egui counterpart of `create_highlighted_markup`).

/// Consecutive runs of `text`, each flagged as matched or not. Positions are
/// byte offsets as returned by `khala_core::highlight::match_positions`; a
/// multi-byte character counts as matched if any of its bytes is.
pub fn split_highlights<'a>(text: &'a str, positions: &[usize]) -> Vec<(&'a str, bool)> {
    let mut runs: Vec<(&str, bool)> = Vec::new();
    let mut run_start = 0;
    let mut run_matched = false;
    let mut next = 0; // index into positions
    for (start, c) in text.char_indices() {
        let end = start + c.len_utf8();
        while next < positions.len() && positions[next] < start {
            next += 1;
        }
        let mut matched = false;
        while next < positions.len() && positions[next] < end {
            matched = true;
            next += 1;
        }
        if start == 0 {
            run_matched = matched;
        } else if matched != run_matched {
            runs.push((&text[run_start..start], run_matched));
            run_start = start;
            run_matched = matched;
        }
    }
    if !text.is_empty() {
        runs.push((&text[run_start..], run_matched));
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text() {
        assert!(split_highlights("", &[]).is_empty());
        assert!(split_highlights("", &[0]).is_empty());
    }

    #[test]
    fn no_matches_is_one_run() {
        assert_eq!(split_highlights("hello", &[]), vec![("hello", false)]);
    }

    #[test]
    fn merges_adjacent_matches() {
        assert_eq!(
            split_highlights("readme.md", &[0, 1, 2, 6]),
            vec![("rea", true), ("dme", false), (".", true), ("md", false)]
        );
    }

    #[test]
    fn match_at_end_and_start() {
        assert_eq!(
            split_highlights("abc", &[0, 2]),
            vec![("a", true), ("b", false), ("c", true)]
        );
        assert_eq!(split_highlights("abc", &[0, 1, 2]), vec![("abc", true)]);
    }

    #[test]
    fn multibyte_chars_stay_whole() {
        // "é" is bytes 1..3; a match on its second byte marks the whole char
        assert_eq!(
            split_highlights("aéb", &[2]),
            vec![("a", false), ("é", true), ("b", false)]
        );
        assert_eq!(
            split_highlights("aéb", &[1, 2]),
            vec![("a", false), ("é", true), ("b", false)]
        );
    }

    #[test]
    fn out_of_range_positions_are_ignored() {
        assert_eq!(split_highlights("ab", &[5]), vec![("ab", false)]);
    }
}
