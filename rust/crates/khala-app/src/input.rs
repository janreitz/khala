//! Frontend-neutral input. Ports `ui::UserInputEvent` from `src/types.h`,
//! minus pixel coordinates: frontends hit-test and report item indices.

use khala_core::keys::KeyCombo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    /// Runs the item's command
    Primary,
    /// Opens the context menu (file search only)
    Secondary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A non-text key, or any key with Ctrl/Alt/Super held
    Key(KeyCombo),
    /// Printable text typed into the query (may be several characters, e.g.
    /// from an input method). Inserted at the cursor.
    Text(String),
    /// The pointer is over item `index` (absolute index into `State::items`)
    HoverItem(usize),
    ClickItem {
        index: usize,
        button: MouseButton,
    },
    /// One step of the scroll wheel: moves the viewport by one item
    Scroll(ScrollDirection),
    /// The global hotkey was pressed (background mode)
    GlobalHotkey,
    /// How many items fit on screen. Sent initially and on every change;
    /// drives how many results the ranker computes.
    Viewport {
        max_visible_items: usize,
    },
}
