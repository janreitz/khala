//! Pixel layout math, ported from `src/ui.cpp` / `src/ui.h` (egui points
//! instead of pixels). Pure functions, no egui types, so they're testable.

pub const BORDER_WIDTH: f32 = 4.0;
pub const ITEMS_SPACING: f32 = 8.0;
pub const CORNER_RADIUS: f32 = 4.0;
pub const TEXT_MARGIN: f32 = 15.0;
pub const INPUT_TEXT_MARGIN: f32 = 10.0;
pub const DESCRIPTION_SPACING: f32 = 10.0;
const INPUT_VERTICAL_PADDING: f32 = 12.0;
const ITEM_VERTICAL_PADDING: f32 = 8.0;

/// Sizes that depend on the configured font size
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub font_size: f32,
}

impl Metrics {
    pub fn new(font_size: i32) -> Self {
        // The config doesn't validate the font size; keep the UI usable
        Self {
            font_size: font_size.clamp(6, 200) as f32,
        }
    }

    pub fn input_height(&self) -> f32 {
        (self.font_size + 2.0 * INPUT_VERTICAL_PADDING).floor()
    }

    pub fn item_height(&self) -> f32 {
        (self.font_size + 2.0 * ITEM_VERTICAL_PADDING).floor()
    }

    /// Top of the first result row
    pub fn items_top(&self) -> f32 {
        BORDER_WIDTH + self.input_height() + ITEMS_SPACING
    }

    /// How many rows fit in a window of `window_height`
    /// (`calculate_max_visible_items`)
    pub fn max_visible_items(&self, window_height: f32) -> usize {
        let available = window_height - 2.0 * BORDER_WIDTH - self.input_height() - ITEMS_SPACING;
        ((available / self.item_height()).floor() as i64).max(1) as usize
    }

    /// Window height for `item_count` results (`calculate_window_height`)
    pub fn window_height(&self, item_count: usize, max_visible_items: usize) -> f32 {
        let input_area = 2.0 * BORDER_WIDTH + self.input_height();
        if item_count == 0 {
            return input_area;
        }
        let visible = item_count.min(max_visible_items);
        input_area + ITEMS_SPACING + visible as f32 * self.item_height()
    }

    /// Top of the row at visible position `visible_pos`
    pub fn row_top(&self, visible_pos: usize) -> f32 {
        self.items_top() + visible_pos as f32 * self.item_height()
    }

    /// The absolute item index under window-relative `y`
    /// (`window_pos_to_item_index`), if any row is there.
    pub fn item_at(
        &self,
        y: f32,
        visible_offset: usize,
        item_count: usize,
        max_visible_items: usize,
    ) -> Option<usize> {
        let top = self.items_top();
        if y < top {
            return None;
        }
        let visible_pos = ((y - top) / self.item_height()).floor() as usize;
        let index = visible_offset + visible_pos;
        (visible_pos < max_visible_items && index < item_count).then_some(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heights_match_cpp() {
        let m = Metrics::new(16);
        assert_eq!(m.input_height(), 40.0);
        assert_eq!(m.item_height(), 32.0);
        assert_eq!(m.window_height(0, 10), 48.0);
        assert_eq!(m.window_height(3, 10), 48.0 + 8.0 + 96.0);
        assert_eq!(m.window_height(50, 10), 48.0 + 8.0 + 320.0);
    }

    #[test]
    fn max_visible() {
        let m = Metrics::new(16);
        // 648 px (60% of 1080): (648 - 8 - 40 - 8) / 32 = 18
        assert_eq!(m.max_visible_items(648.0), 18);
        assert_eq!(m.max_visible_items(10.0), 1);
        // The window height for that many rows fits again
        assert!(m.window_height(100, 18) <= 648.0);
    }

    #[test]
    fn hit_testing() {
        let m = Metrics::new(16);
        let top = m.items_top();
        assert_eq!(top, 52.0);
        assert_eq!(m.item_at(10.0, 0, 5, 10), None);
        assert_eq!(m.item_at(top - 0.5, 0, 5, 10), None);
        assert_eq!(m.item_at(top, 0, 5, 10), Some(0));
        assert_eq!(m.item_at(top + 33.0, 0, 5, 10), Some(1));
        // With a scroll offset the index is absolute
        assert_eq!(m.item_at(top + 33.0, 7, 20, 10), Some(8));
        // Beyond the last item / beyond the visible rows
        assert_eq!(m.item_at(top + 5.0 * 32.0, 0, 5, 10), None);
        assert_eq!(m.item_at(top + 10.0 * 32.0, 0, 50, 10), None);
    }

    #[test]
    fn silly_font_sizes_are_clamped() {
        assert!(Metrics::new(0).item_height() > 0.0);
        assert!(Metrics::new(-5).input_height() > 0.0);
    }
}
