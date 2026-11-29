//! UI state. Ports `ui::State` and `ui::AppMode` from `src/ui.h`.

use khala_core::actions::{Command, Item};
use khala_core::grep::GrepUpdate;
use khala_core::ranker::ResultUpdate;
use khala_core::symbols::SymbolStatus;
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
    /// `#` prefix: file contents, searched by ripgrep (`khala_core::grep`)
    ContentSearch { query: String },
    /// `:` prefix: definitions found by ctags (`khala_core::symbols`)
    SymbolSearch { query: String },
    /// `@` prefix (experimental): the changes, commits and branches of the
    /// repository khala was started in (`crate::git`)
    GitLens { query: String },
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
    /// Last content search update, for the status line (running, how many
    /// matches, capped)
    pub last_grep_update: Option<GrepUpdate>,
    /// In content search, what each item stands for (same order)
    pub grep_rows: Vec<crate::files::GrepRow>,
    /// Last symbol indexing update (running, how many, errors), for the
    /// status line
    pub last_symbol_status: Option<SymbolStatus>,
    /// In symbol search, how many symbols match (more than are listed)
    pub symbol_matches: usize,
    /// In symbol search, what each item stands for (same order)
    pub symbol_rows: Vec<crate::symbols::SymbolRow>,
    /// Last git lens refresh; kept when leaving the lens, so coming back
    /// shows it while a fresh one runs
    pub last_git_update: Option<khala_core::git::GitUpdate>,
    /// In the git lens, what each item stands for (same order)
    pub git_rows: Vec<crate::git::GitRow>,

    pub history: Vec<String>,
    pub history_navigation: Option<HistoryNavigation>,
}

impl State {
    /// Empty file search with the given history; `max_visible_items` starts
    /// at 10 until the frontend reports the real viewport.
    pub fn new(history: Vec<String>, background_mode_active: bool) -> Self {
        Self {
            input: String::new(),
            cursor: 0,
            mode: AppMode::FileSearch {
                query: String::new(),
            },
            items: Vec::new(),
            visible_offset: 0,
            selected: 0,
            max_visible_items: 10,
            background_mode_active,
            last_file_update: None,
            last_grep_update: None,
            grep_rows: Vec::new(),
            last_symbol_status: None,
            symbol_matches: 0,
            symbol_rows: Vec::new(),
            last_git_update: None,
            git_rows: Vec::new(),
            history,
            history_navigation: None,
        }
    }

    pub fn selected_item(&self) -> Option<&Item> {
        self.items.get(self.selected)
    }

    /// Switches to error mode (if not already there) and adds `error` as an
    /// item. Ports `State::push_error`.
    pub fn push_error(&mut self, error: &str) {
        if !self.has_errors() {
            self.mode = AppMode::Error;
            self.items.clear();
        }
        self.selected = usize::MAX;
        self.items.push(Item {
            title: format!("\u{26a0} {error}"),
            description: String::new(),
            path: None,
            command: Command::Noop,
            hotkey: None,
        });
    }

    pub fn has_errors(&self) -> bool {
        matches!(self.mode, AppMode::Error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_error_enters_error_mode_and_accumulates() {
        let mut s = State::new(vec![], false);
        s.items.push(Item {
            title: "x".into(),
            description: String::new(),
            path: None,
            command: Command::Noop,
            hotkey: None,
        });
        s.push_error("one");
        assert!(s.has_errors());
        assert_eq!(s.items.len(), 1);
        assert_eq!(s.items[0].title, "\u{26a0} one");
        assert!(s.selected_item().is_none());
        s.push_error("two");
        assert_eq!(s.items.len(), 2);
    }
}
