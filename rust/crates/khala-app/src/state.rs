//! UI state. Ports `ui::State` and `ui::AppMode` from `src/ui.h`.

use khala_core::actions::Item;
use khala_core::ranker::ResultUpdate;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub enum AppMode {
    /// Default: streaming file search over the index
    FileSearch { query: String },
    /// Actions for one file or directory (Tab/Right/secondary click)
    ContextMenu {
        title: String,
        selected_file: PathBuf,
    },
    /// `!` prefix: desktop applications
    AppSearch { query: String },
    /// `>` prefix: built-in and custom utility commands
    CommandSearch { query: String },
    /// Errors are shown as items until the input changes
    Error,
}

/// Browsing the query history with Up/Down from the input
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryNavigation {
    pub index: usize,
    /// The input before history navigation started, restored on leaving it
    pub saved_input: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub input: String,
    /// Byte offset into `input`, always on a char boundary
    pub cursor: usize,
    pub mode: AppMode,

    pub items: Vec<Item>,
    /// Index of the first visible item
    pub visible_offset: usize,
    /// Absolute index into `items`. Out of range means nothing is selected
    /// (the C++ uses SIZE_MAX in error mode).
    pub selected: usize,
    pub max_visible_items: usize,

    pub background_mode_active: bool,

    /// Last file search update: restores results when leaving the context
    /// menu, and holds the progress info (files indexed, scan complete,
    /// total matches) shown in the status line.
    pub last_file_update: Option<ResultUpdate>,

    pub history: Vec<String>,
    pub history_navigation: Option<HistoryNavigation>,
}

impl State {
    pub fn selected_item(&self) -> Option<&Item> {
        self.items.get(self.selected)
    }

    /// Switches to error mode (if not already there) and adds `error` as an
    /// item. Ports `State::push_error`.
    pub fn push_error(&mut self, error: &str) {
        let _ = error;
        todo!()
    }

    pub fn has_errors(&self) -> bool {
        matches!(self.mode, AppMode::Error)
    }
}
