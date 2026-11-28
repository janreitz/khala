//! Frontend-agnostic app model: everything khala does except drawing and
//! talking to the windowing system.
//!
//! Ports the state machine in `src/ui.cpp` (`handle_user_input`,
//! `handle_keyboard_input`, `State`) and the orchestration in
//! `src/launcher.cpp` (what happens on each high-level event: mode switching
//! by `!`/`>` prefix, driving the ranker, running commands, history, error
//! mode, hide/quit).
//!
//! A frontend:
//! 1. creates an [`App`], passing a `notify` callback that wakes its event
//!    loop when new results arrive (called from another thread),
//! 2. translates native events into [`Input`]s and calls [`App::handle`],
//!    acting on the returned [`FrontendRequest`]s,
//! 3. calls [`App::poll_results`] when woken and renders [`App::state`].
//!
//! Deviations from the C++:
//! - Inputs are frontend-neutral: frontends do hit-testing and report item
//!   indices, not pixel positions (`window_pos_to_item_index` and the pixel
//!   layout constants move into each frontend).
//! - Stale ranker updates (for an older query) are ignored.
//! - Quitting doesn't wait for the indexer: it's stopped via its stop flag.

// Phase 0: the interfaces are stubs (todo!()), so some fields are never
// read yet. Remove once the Phase 1/2 implementations land.
#![allow(dead_code)]

pub mod input;
pub mod layout;
pub mod state;
pub mod update;

pub use input::{Input, MouseButton, ScrollDirection};
pub use state::{AppMode, State};

use khala_core::config::Config;
use khala_core::ranker::Notify;

/// What the app asks the frontend to do; the frontend owns the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontendRequest {
    Quit,
    Hide,
    /// The global hotkey was pressed: show if hidden, hide if shown
    ToggleVisibility,
}

#[derive(Debug, Clone, Default)]
pub struct AppOptions {
    /// Whether the frontend actually runs in background mode (the config may
    /// ask for it, but it's only possible where a global hotkey could be
    /// registered). Decides whether Escape and actions hide or quit.
    pub background_mode_active: bool,
}

pub struct App {
    // Implementation-defined: config, state, Arc<StreamingIndex>, ranker,
    // results slot, indexer thread + stop flag, desktop apps, global actions,
    // history
}

impl App {
    /// Starts indexing `config.index_roots` and the ranker, scans desktop
    /// apps and loads history. Returns quickly; indexing runs in the
    /// background.
    pub fn new(config: Config, options: AppOptions, notify: Notify) -> Self {
        let _ = (config, options, notify);
        todo!()
    }

    pub fn handle(&mut self, input: Input) -> Vec<FrontendRequest> {
        let _ = input;
        todo!()
    }

    /// Takes the latest ranker update, if any, and applies it to the state.
    /// Returns whether the state changed (the frontend should redraw).
    pub fn poll_results(&mut self) -> bool {
        todo!()
    }

    /// Resets the UI state for the next activation, as the C++ does on hide
    /// (input, selection, mode, history navigation, ranker query).
    pub fn on_hidden(&mut self) {
        todo!()
    }

    pub fn state(&self) -> &State {
        todo!()
    }

    pub fn config(&self) -> &Config {
        todo!()
    }

    /// The current query, lowercased, for highlighting matches in titles
    /// (`khala_core::highlight::match_positions`). `None` outside search
    /// modes.
    pub fn highlight_query(&self) -> Option<Vec<u8>> {
        todo!()
    }

    /// Saves history and config like the C++ does on exit, then stops the
    /// indexer and ranker without waiting for the scan to finish.
    pub fn shutdown(self) {
        todo!()
    }
}
