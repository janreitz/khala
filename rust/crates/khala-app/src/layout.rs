//! Frontend-independent layout helpers from `src/ui.cpp`. Pixel sizes
//! (`calculate_abs_item_height` etc.) are frontend business and not here.

use crate::state::State;

/// e.g. `1.2M` / `35.0K` / `950`, like the C++ `format_file_count`
pub fn format_file_count(count: usize) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}K", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

/// The status text shown with the results, like `create_pagination_text`
pub fn pagination_text(
    visible_offset: usize,
    max_visible_items: usize,
    total_results: usize,
    total_matches: usize,
) -> String {
    if total_matches == 0 || total_results <= max_visible_items {
        return String::new();
    }
    let start = visible_offset + 1;
    let end = (visible_offset + max_visible_items).min(total_results);
    format!("{start}-{end}/{}", format_file_count(total_matches))
}

/// Scrolls so the selected item is visible. Returns whether the offset
/// changed. Ports `adjust_visible_range`.
///
/// Deviation: with nothing selected (error mode, `selected` out of range)
/// it doesn't scroll; the C++ would compute a huge offset from SIZE_MAX.
pub fn adjust_visible_range(state: &mut State, max_visible_items: usize) -> bool {
    let old = state.visible_offset;
    if state.items.is_empty() {
        state.visible_offset = 0;
    }
    if state.selected < state.items.len() {
        if state.selected < state.visible_offset {
            state.visible_offset = state.selected;
        } else if state.selected >= state.visible_offset + max_visible_items {
            state.visible_offset = state.selected + 1 - max_visible_items;
        }
    }
    state.visible_offset != old
}

/// How many results to request from the ranker: the visible ones plus one
/// page of look-ahead. Ports `required_item_count`.
pub fn required_item_count(state: &State, max_visible_items: usize) -> usize {
    state.visible_offset + max_visible_items * 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use khala_core::actions::{Command, Item};

    #[test]
    fn file_count() {
        assert_eq!(format_file_count(0), "0");
        assert_eq!(format_file_count(950), "950");
        assert_eq!(format_file_count(999), "999");
        assert_eq!(format_file_count(1000), "1.0K");
        assert_eq!(format_file_count(35_000), "35.0K");
        assert_eq!(format_file_count(1_250_000), "1.2M");
        assert_eq!(format_file_count(1_260_000), "1.3M");
    }

    #[test]
    fn pagination() {
        assert_eq!(pagination_text(0, 10, 10, 500), "");
        assert_eq!(pagination_text(0, 10, 20, 0), "");
        assert_eq!(pagination_text(0, 10, 20, 500), "1-10/500");
        assert_eq!(pagination_text(15, 10, 20, 2000), "16-20/2.0K");
    }

    fn state_with(n: usize) -> State {
        let mut s = State::new(vec![], false);
        for _ in 0..n {
            s.items.push(Item {
                title: String::new(),
                description: String::new(),
                path: None,
                command: Command::Noop,
                hotkey: None,
            });
        }
        s
    }

    #[test]
    fn adjust_scrolls_both_ways() {
        let mut s = state_with(30);
        s.selected = 12;
        assert!(adjust_visible_range(&mut s, 10));
        assert_eq!(s.visible_offset, 3);
        assert!(!adjust_visible_range(&mut s, 10));
        s.selected = 1;
        assert!(adjust_visible_range(&mut s, 10));
        assert_eq!(s.visible_offset, 1);
    }

    #[test]
    fn adjust_empty_and_nothing_selected() {
        let mut s = state_with(0);
        s.visible_offset = 4;
        assert!(adjust_visible_range(&mut s, 10));
        assert_eq!(s.visible_offset, 0);
        let mut s = state_with(5);
        s.selected = usize::MAX;
        assert!(!adjust_visible_range(&mut s, 3));
    }

    #[test]
    fn required_count() {
        let mut s = state_with(0);
        s.visible_offset = 5;
        assert_eq!(required_item_count(&s, 10), 25);
    }
}
