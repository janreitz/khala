//! Frontend-independent layout helpers from `src/ui.cpp`. Pixel sizes
//! (`calculate_abs_item_height` etc.) are frontend business and not here.

use crate::state::State;

/// e.g. `1.2M` / `35K` / `950`, like the C++ `format_file_count`
pub fn format_file_count(count: usize) -> String {
    let _ = count;
    todo!()
}

/// The status text shown with the results, like `create_pagination_text`
pub fn pagination_text(
    visible_offset: usize,
    max_visible_items: usize,
    total_results: usize,
    total_matches: usize,
) -> String {
    let _ = (
        visible_offset,
        max_visible_items,
        total_results,
        total_matches,
    );
    todo!()
}

/// Scrolls so the selected item is visible. Returns whether the offset
/// changed. Ports `adjust_visible_range`.
pub fn adjust_visible_range(state: &mut State, max_visible_items: usize) -> bool {
    let _ = (state, max_visible_items);
    todo!()
}

/// How many results to request from the ranker: the visible ones plus one
/// page of look-ahead. Ports `required_item_count`.
pub fn required_item_count(state: &State, max_visible_items: usize) -> usize {
    state.visible_offset + max_visible_items * 2
}
