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
//!    acting on the returned [`FrontendRequest`]s (after hiding the window it
//!    calls [`App::on_hidden`]),
//! 3. calls [`App::poll_results`] when woken and renders [`App::state`].
//!
//! Deviations from the C++:
//! - Inputs are frontend-neutral: frontends do hit-testing and report item
//!   indices, not pixel positions (`window_pos_to_item_index` and the pixel
//!   layout constants move into each frontend).
//! - Stale ranker updates (for an older query) are ignored.
//! - Quitting doesn't wait for the indexer: it's stopped via its stop flag.
//! - The app doesn't know whether the window is visible: the global hotkey
//!   and Escape in background mode become [`FrontendRequest::ToggleVisibility`],
//!   and the frontend calls [`App::on_hidden`] whenever it hides the window.
//! - Items that no longer fit the mode are cleared instead of lingering:
//!   leaving the context menu without cached results, switching from
//!   errors/apps/commands/context menu back to file search, and hiding.
//! - Config warnings at startup are passed in via [`AppOptions::startup_errors`].

pub mod files;
pub mod input;
pub mod layout;
pub mod state;
pub mod update;

pub use input::{Input, MouseButton, ScrollDirection};
pub use state::{AppMode, State};

use khala_core::actions::{Command, CustomCommand, Effect, Item, global_actions, process_command};
use khala_core::apps::{ApplicationInfo, scan_app_infos};
use khala_core::config::Config;
use khala_core::fuzzy;
use khala_core::history::{load_history, save_history};
use khala_core::index::StreamingIndex;
use khala_core::indexer::{ScanOptions, scan_streaming};
use khala_core::platform::history_path;
use khala_core::ranker::{Notify, ResultUpdate, StreamingRanker, rank_top_n};
use khala_core::slot::LastWriterWins;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use update::Event;

/// What the app asks the frontend to do; the frontend owns the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontendRequest {
    Quit,
    /// Hide the window, then call [`App::on_hidden`]
    Hide,
    /// The global hotkey was pressed (or Escape in background mode): show if
    /// hidden; if shown, hide and call [`App::on_hidden`]
    ToggleVisibility,
}

#[derive(Debug, Clone, Default)]
pub struct AppOptions {
    /// Whether the frontend actually runs in background mode (the config may
    /// ask for it, but it's only possible where a global hotkey could be
    /// registered). Decides whether Escape and actions hide or quit.
    pub background_mode_active: bool,
    /// Where history is loaded from and saved to; `None` means
    /// `platform::history_path()`.
    pub history_path: Option<PathBuf>,
    /// Desktop applications for `!` search; `None` scans the system. Tests
    /// pass `Some(vec![])` or their own list.
    pub desktop_apps: Option<Vec<ApplicationInfo>>,
    /// Config warnings etc., shown as errors at startup
    pub startup_errors: Vec<String>,
}

struct Indexer {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

pub struct App {
    config: Config,
    state: State,
    index: Arc<StreamingIndex>,
    results: Arc<LastWriterWins<ResultUpdate>>,
    ranker: StreamingRanker,
    indexer: Option<Indexer>,
    desktop_apps: Vec<ApplicationInfo>,
    global_actions: Vec<Item>,
    history_path: PathBuf,
    /// The lowercased file query the ranker was last given; results for any
    /// other query are stale
    file_query: String,
    /// Whether `state.items` are file results (or a restored cache)
    items_are_files: bool,
}

fn start_indexer(config: &Config, index: &Arc<StreamingIndex>) -> Indexer {
    let options = ScanOptions {
        roots: config.index_roots.iter().cloned().collect(),
        ignore_dirs: config.ignore_dirs.clone(),
        ignore_dir_names: config.ignore_dir_names.iter().map(OsString::from).collect(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let handle = {
        let stop = Arc::clone(&stop);
        let index = Arc::clone(index);
        std::thread::spawn(move || scan_streaming(&options, &index, &stop))
    };
    Indexer { stop, handle }
}

impl Indexer {
    /// Stops the scan (promptly) and waits for the thread
    fn stop_and_join(self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.handle.join();
    }
}

impl App {
    /// Starts indexing `config.index_roots` and the ranker, scans desktop
    /// apps and loads history. Returns quickly; indexing runs in the
    /// background.
    pub fn new(config: Config, options: AppOptions, notify: Notify) -> Self {
        let history_path = options.history_path.unwrap_or_else(history_path);
        let mut state = State::new(load_history(&history_path), options.background_mode_active);
        for error in &options.startup_errors {
            state.push_error(error);
        }
        let desktop_apps = options.desktop_apps.unwrap_or_else(scan_app_infos);
        let global_actions = global_actions(&config);

        let index = Arc::new(StreamingIndex::new());
        let results = Arc::new(LastWriterWins::new());
        let indexer = Some(start_indexer(&config, &index));
        let ranker = StreamingRanker::new(Arc::clone(&index), Arc::clone(&results), notify);
        ranker.update_request(
            String::new(),
            layout::required_item_count(&state, state.max_visible_items),
        );
        Self {
            config,
            state,
            index,
            results,
            ranker,
            indexer,
            desktop_apps,
            global_actions,
            history_path,
            file_query: String::new(),
            items_are_files: false,
        }
    }

    pub fn handle(&mut self, input: Input) -> Vec<FrontendRequest> {
        let events = update::handle_input(&mut self.state, &input, &self.config);
        if matches!(input, Input::Viewport { .. }) {
            let max = self.state.max_visible_items;
            layout::adjust_visible_range(&mut self.state, max);
        }
        let mut requests = Vec::new();
        let mut effects = Vec::new();
        for event in events {
            self.process_event(event, &mut requests, &mut effects);
        }
        for effect in effects {
            match effect {
                Effect::Quit => requests.push(FrontendRequest::Quit),
                Effect::HideWindow => requests.push(FrontendRequest::Hide),
                Effect::ReloadIndex => self.reload_index(),
            }
        }
        requests
    }

    fn required_count(&self) -> usize {
        layout::required_item_count(&self.state, self.state.max_visible_items)
    }

    fn push_error(&mut self, error: &str) {
        self.state.push_error(error);
        self.items_are_files = false;
    }

    fn process_event(
        &mut self,
        event: Event,
        requests: &mut Vec<FrontendRequest>,
        effects: &mut Vec<Effect>,
    ) {
        match event {
            Event::VisibilityToggleRequested => {
                if self.state.background_mode_active {
                    requests.push(FrontendRequest::ToggleVisibility);
                }
            }
            Event::ExitRequested => effects.push(Effect::Quit),
            Event::SelectionChanged => {
                let max = self.state.max_visible_items;
                if layout::adjust_visible_range(&mut self.state, max) {
                    self.ranker.update_requested_count(self.required_count());
                }
            }
            Event::ViewportChanged => {
                self.ranker.update_requested_count(self.required_count());
            }
            Event::ActionRequested(command) => self.run_command(&command, effects),
            Event::ContextMenuToggled => self.on_context_menu_toggled(),
            Event::CursorPositionChanged => {}
            Event::InputChanged => self.on_input_changed(),
        }
    }

    fn run_command(&mut self, command: &Command, effects: &mut Vec<Effect>) {
        if matches!(self.state.mode, AppMode::FileSearch { .. }) && !self.state.input.is_empty() {
            self.state.history.push(self.state.input.clone());
        }
        match process_command(command, &self.config) {
            Err(error) => self.push_error(&error),
            Ok(Some(effect)) => effects.push(effect),
            Ok(None) => {
                if self.config.quit_on_action {
                    effects.push(if self.state.background_mode_active {
                        Effect::HideWindow
                    } else {
                        Effect::Quit
                    });
                }
            }
        }
    }

    /// Leaving the context menu restores the file results
    fn on_context_menu_toggled(&mut self) {
        if matches!(self.state.mode, AppMode::FileSearch { .. }) {
            self.state.items = match &self.state.last_file_update {
                Some(update) => files::convert_file_results(&update.results),
                None => Vec::new(),
            };
            self.items_are_files = true;
            self.state.selected = 0;
            self.state.visible_offset = 0;
        } else {
            self.items_are_files = false;
        }
    }

    fn on_input_changed(&mut self) {
        self.state.selected = 0;
        self.state.visible_offset = 0;
        let input = self.state.input.clone();
        if let Some(query) = input.strip_prefix('>') {
            self.ranker.pause();
            self.state.mode = AppMode::CommandSearch {
                query: query.to_owned(),
            };
            let query_lower = fuzzy::lowercase_query(query);
            self.state.items = rank_all(&self.global_actions, |item| {
                fuzzy::score(
                    format!("{}{}", item.title, item.description).as_bytes(),
                    &query_lower,
                )
            });
            self.items_are_files = false;
        } else if let Some(query) = input.strip_prefix('!') {
            self.ranker.pause();
            self.state.mode = AppMode::AppSearch {
                query: query.to_owned(),
            };
            let query_lower = fuzzy::lowercase_query(query);
            let ranked = rank_top_n(
                &self.desktop_apps,
                |app| {
                    fuzzy::score(
                        format!("{}{}", app.name, app.description).as_bytes(),
                        &query_lower,
                    )
                },
                self.desktop_apps.len(),
            );
            self.state.items = ranked
                .into_iter()
                .map(|(i, _)| {
                    let app = &self.desktop_apps[i];
                    Item {
                        title: app.name.clone(),
                        description: app.description.clone(),
                        path: None,
                        command: Command::Custom(CustomCommand {
                            path: None,
                            shell_cmd: app.exec_command.clone(),
                            shell: self.config.default_shell.clone(),
                            stdout_to_clipboard: false,
                        }),
                        hotkey: None,
                    }
                })
                .collect();
            self.items_are_files = false;
        } else {
            self.state.mode = AppMode::FileSearch {
                query: input.clone(),
            };
            if !self.items_are_files {
                self.state.items.clear();
            }
            self.file_query = input.to_ascii_lowercase();
            self.ranker
                .update_request(self.file_query.clone(), self.required_count());
            self.ranker.resume();
        }
    }

    /// Stops the scan, clears the index and scans again
    fn reload_index(&mut self) {
        if let Some(indexer) = self.indexer.take() {
            indexer.stop_and_join();
        }
        self.index.clear();
        self.state.items.clear();
        self.state.last_file_update = None;
        self.indexer = Some(start_indexer(&self.config, &self.index));
        self.ranker
            .update_request(self.file_query.clone(), self.required_count());
    }

    /// Takes the latest ranker update, if any, and applies it to the state.
    /// Returns whether the state changed (the frontend should redraw).
    pub fn poll_results(&mut self) -> bool {
        let Some(update) = self.results.take() else {
            return false;
        };
        if update.query != self.file_query {
            return false;
        }
        if !matches!(self.state.mode, AppMode::FileSearch { .. }) {
            return false;
        }
        self.state.items = files::convert_file_results(&update.results);
        self.state.last_file_update = Some(update);
        self.items_are_files = true;
        true
    }

    /// Resets the UI state for the next activation, as the C++ does on hide
    /// (input, selection, mode, history navigation, ranker query).
    pub fn on_hidden(&mut self) {
        let state = &mut self.state;
        state.input.clear();
        state.cursor = 0;
        state.selected = 0;
        state.visible_offset = 0;
        state.mode = AppMode::FileSearch {
            query: String::new(),
        };
        state.history_navigation = None;
        state.items.clear();
        state.last_file_update = None;
        self.items_are_files = true;
        self.file_query.clear();
        self.ranker
            .update_request(String::new(), self.required_count());
        self.ranker.resume();
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The slot the ranker writes to. Exposed so tests can inject updates.
    #[doc(hidden)]
    pub fn results_slot(&self) -> &Arc<LastWriterWins<ResultUpdate>> {
        &self.results
    }

    /// The lowercased file query the ranker currently works on
    #[doc(hidden)]
    pub fn file_query(&self) -> &str {
        &self.file_query
    }

    /// The current query, lowercased, for highlighting matches in titles
    /// (`khala_core::highlight::match_positions`). `None` outside search
    /// modes.
    pub fn highlight_query(&self) -> Option<Vec<u8>> {
        match &self.state.mode {
            AppMode::FileSearch { query }
            | AppMode::AppSearch { query }
            | AppMode::CommandSearch { query } => Some(fuzzy::lowercase_query(query)),
            AppMode::ContextMenu { .. } | AppMode::Error => None,
        }
    }

    /// Saves history and config like the C++ does on exit, then stops the
    /// indexer and ranker without waiting for the scan to finish.
    pub fn shutdown(mut self) {
        if let Err(e) = save_history(&self.history_path, &self.state.history) {
            eprintln!(
                "Could not write history to {}: {e}",
                self.history_path.display()
            );
        }
        // A config that wasn't loaded from a file has nowhere to go
        if !self.config.config_path.as_os_str().is_empty()
            && let Err(e) = self.config.save(&self.config.config_path)
        {
            eprintln!(
                "Could not write config to {}: {e}",
                self.config.config_path.display()
            );
        }
        if let Some(indexer) = self.indexer.take() {
            // Setting the flag first makes the join prompt
            indexer.stop_and_join();
        }
        drop(self.ranker);
    }
}

/// Items ordered by score (best first), all matching ones
fn rank_all(items: &[Item], score: impl Fn(&Item) -> Option<f32>) -> Vec<Item> {
    rank_top_n(items, score, items.len())
        .into_iter()
        .map(|(i, _)| items[i].clone())
        .collect()
}
