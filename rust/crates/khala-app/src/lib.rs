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
pub mod git;
pub mod input;
pub mod layout;
pub mod picks;
pub mod sources;
pub mod state;
pub mod symbols;
pub mod update;

pub use input::{Input, MouseButton, ScrollDirection};
pub use state::{AppMode, State};

use khala_core::actions::{Command, CustomCommand, Effect, Item, global_actions, process_command};
use khala_core::apps::{ApplicationInfo, scan_app_infos};
use khala_core::config::Config;
use khala_core::fuzzy;
use khala_core::git::{GitLens, GitUpdate};
use khala_core::grep::{Grep, GrepUpdate};
use khala_core::history::{load_history, save_history};
use khala_core::index::StreamingIndex;
use khala_core::indexer::{ScanOptions, scan_streaming};
use khala_core::platform::{history_path, user_data_dir};
use khala_core::ranker::{Notify, RankerOptions, ResultUpdate, StreamingRanker, rank_top_n};
use khala_core::slot::LastWriterWins;
use khala_core::sources::Sources;
use khala_core::symbols::{SymbolIndex, usages_regex};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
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
    /// The frecency pick log; `None` means `pick_log.txt` next to the
    /// history file
    pub picks_path: Option<PathBuf>,
    /// Desktop applications for `!` search; `None` scans the system. Tests
    /// pass `Some(vec![])` or their own list.
    pub desktop_apps: Option<Vec<ApplicationInfo>>,
    /// Config warnings etc., shown as errors at startup
    pub startup_errors: Vec<String>,
    /// Directories to index instead of `config.index_roots`. Kept out of the
    /// config so that saving it on shutdown doesn't persist them.
    pub index_roots: Option<BTreeSet<PathBuf>>,
    /// With an empty query, list all indexed files (shallowest first)
    /// instead of nothing
    pub empty_query_lists_all: bool,
    /// File search finds only directories, see [`ScanOptions::dirs_only`]
    pub dirs_only: bool,
    /// Show file results relative to the index root they're in, see
    /// [`App::set_relative_paths`]
    pub relative_paths: bool,
    /// One content search row per file instead of per match, see
    /// [`App::set_group_matches`]
    pub group_matches: bool,
    /// Where the git lens (`@`) looks for a repository; `None` means the
    /// current directory
    pub git_dir: Option<PathBuf>,
    /// Where custom source lists are cached between runs; `None` means
    /// `<user data dir>/sources`
    pub sources_cache_dir: Option<PathBuf>,
}

struct Indexer {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

pub struct App {
    config: Config,
    /// What gets indexed: `config.index_roots` unless overridden
    index_roots: BTreeSet<PathBuf>,
    state: State,
    index: Arc<StreamingIndex>,
    results: Arc<LastWriterWins<ResultUpdate>>,
    ranker: StreamingRanker,
    indexer: Option<Indexer>,
    desktop_apps: Vec<ApplicationInfo>,
    global_actions: Vec<Item>,
    grep: Grep,
    grep_results: Arc<LastWriterWins<GrepUpdate>>,
    /// The content query rg was last started with
    grep_query: String,
    history_path: PathBuf,
    /// The pick log, unless frecency is off in the config
    picks: Option<picks::Picks>,
    /// The lowercased file query the ranker was last given; results for any
    /// other query are stale
    file_query: String,
    /// Whether `state.items` are file results (or a restored cache)
    items_are_files: bool,
    relative_paths: bool,
    group_matches: bool,
    /// Symbols for `:` search: indexed by ctags on first use, then kept for
    /// the session (until the file index is reloaded)
    symbols: Option<SymbolIndex>,
    /// Wakes the frontend; the symbol index gets a copy when it starts
    notify: Notify,
    git: GitLens,
    git_results: Arc<LastWriterWins<GitUpdate>>,
    git_dir: PathBuf,
    /// What symbol search (`:`) indexes, see [`symbol_roots`]
    symbol_roots: Vec<PathBuf>,
    /// Kept for re-indexing, see [`AppOptions::dirs_only`]
    dirs_only: bool,
    /// The git lens refresh whose update is awaited (older ones are dropped)
    git_generation: u64,
    /// Custom sources (`sources/*.ini`), see [`sources`]
    sources: Sources,
}

fn start_indexer(
    config: &Config,
    roots: &BTreeSet<PathBuf>,
    dirs_only: bool,
    index: &Arc<StreamingIndex>,
) -> Indexer {
    let options = ScanOptions {
        roots: roots.iter().cloned().collect(),
        ignore_dirs: config.ignore_dirs.clone(),
        ignore_dir_names: config.ignore_dir_names.iter().map(OsString::from).collect(),
        dirs_only,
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
    /// Starts indexing `config.index_roots` (or `options.index_roots`) and
    /// the ranker, scans desktop
    /// apps and loads history. Returns quickly; indexing runs in the
    /// background.
    pub fn new(config: Config, options: AppOptions, notify: Notify) -> Self {
        let history_path = options.history_path.unwrap_or_else(history_path);
        let picks = config.frecency.then(|| {
            let picks = picks::Picks::load(
                options
                    .picks_path
                    .unwrap_or_else(|| history_path.with_file_name("pick_log.txt")),
            );
            let cwd = std::env::current_dir().and_then(std::fs::canonicalize);
            match cwd.ok().as_deref().and_then(khala_core::frecency::file_key) {
                Some(cwd) if options.dirs_only => picks.without_boost(cwd),
                _ => picks,
            }
        });
        let mut state = State::new(load_history(&history_path), options.background_mode_active);
        state.dirs_only = options.dirs_only;
        for error in &options.startup_errors {
            state.push_error(error);
        }
        let desktop_apps = options.desktop_apps.unwrap_or_else(scan_app_infos);
        let global_actions = global_actions(&config);

        let index = Arc::new(StreamingIndex::new());
        let results = Arc::new(LastWriterWins::new());
        let explicit_roots = options.index_roots.clone();
        let index_roots = options
            .index_roots
            .unwrap_or_else(|| config.index_roots.clone());
        let indexer = Some(start_indexer(
            &config,
            &index_roots,
            options.dirs_only,
            &index,
        ));
        let grep_results = Arc::new(LastWriterWins::new());
        let grep = Grep::new(Arc::clone(&grep_results), Arc::clone(&notify));
        let git_results = Arc::new(LastWriterWins::new());
        let git = GitLens::new(Arc::clone(&git_results), Arc::clone(&notify));
        let git_dir = options
            .git_dir
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let symbol_roots = symbol_roots(explicit_roots.as_ref(), &git_dir);
        let sources = Sources::new(
            config.sources.clone(),
            Some(
                options
                    .sources_cache_dir
                    .unwrap_or_else(|| user_data_dir().join("sources")),
            ),
            Arc::clone(&notify),
        );
        ensure_mixed(&sources);
        let ranker = StreamingRanker::with_options(
            Arc::clone(&index),
            Arc::clone(&results),
            Arc::clone(&notify),
            RankerOptions {
                empty_query_lists_all: options.empty_query_lists_all,
            },
        );
        if let Some(picks) = &picks {
            ranker.set_boosts(picks.boosts());
        }
        ranker.update_request(
            String::new(),
            layout::required_item_count(&state, state.max_visible_items),
        );
        Self {
            config,
            index_roots,
            state,
            index,
            results,
            ranker,
            indexer,
            desktop_apps,
            global_actions,
            grep,
            grep_results,
            grep_query: String::new(),
            history_path,
            picks,
            file_query: String::new(),
            items_are_files: false,
            relative_paths: options.relative_paths,
            group_matches: options.group_matches,
            symbols: None,
            notify,
            git,
            git_results,
            git_dir,
            symbol_roots,
            dirs_only: options.dirs_only,
            git_generation: 0,
            sources,
        }
    }

    pub fn group_matches(&self) -> bool {
        self.group_matches
    }

    /// Limits file search to files or directories, or lifts the limit.
    /// The ranker starts over; results of the old kinds are ignored.
    pub fn set_kinds(&mut self, kinds: khala_core::ranker::Kinds) {
        if self.state.kinds == kinds {
            return;
        }
        self.state.kinds = kinds;
        self.ranker.set_kinds(kinds);
        if matches!(self.state.mode, AppMode::FileSearch { .. }) {
            self.state.selected = 0;
            self.state.visible_offset = 0;
        }
    }

    /// One content search row per file (with all its matches), or per
    /// match. Takes effect at once.
    pub fn set_group_matches(&mut self, group: bool) {
        if self.group_matches != group {
            self.group_matches = group;
            self.state.selected = 0;
            self.state.visible_offset = 0;
            self.refresh_grep_items();
        }
    }

    /// Rebuilds the content search items from the last update
    fn refresh_grep_items(&mut self) {
        if matches!(self.state.mode, AppMode::ContentSearch { .. })
            && let Some(update) = &self.state.last_grep_update
        {
            let (items, rows) =
                files::convert_grep_update(update, &self.path_roots(), self.group_matches);
            self.state.items = items;
            self.state.grep_rows = rows;
        }
    }

    /// The index roots to show file paths relative to: none for absolute
    fn path_roots(&self) -> Vec<PathBuf> {
        if self.relative_paths {
            // As the indexer reports them: below the canonical roots (on
            // Windows e.g. without 8.3 short names)
            self.index_roots
                .iter()
                .map(|root| khala_core::indexer::canonical(root).unwrap_or_else(|_| root.clone()))
                .collect()
        } else {
            Vec::new()
        }
    }

    pub fn relative_paths(&self) -> bool {
        self.relative_paths
    }

    /// Shows file results relative to their index root, or absolute. Takes
    /// effect at once: the current results are converted again.
    pub fn set_relative_paths(&mut self, relative: bool) {
        if self.relative_paths == relative {
            return;
        }
        self.relative_paths = relative;
        if self.items_are_files && matches!(self.state.mode, AppMode::FileSearch { .. }) {
            self.show_file_results();
        }
        self.refresh_grep_items();
        self.refresh_symbol_items();
    }

    /// Ranks the symbols found so far for the current `:` query
    fn refresh_symbol_items(&mut self) {
        let AppMode::SymbolSearch { query } = &self.state.mode else {
            return;
        };
        let Some(index) = &self.symbols else {
            return;
        };
        if let Some(error) = self
            .state
            .last_symbol_status
            .as_ref()
            .and_then(|s| s.error.as_deref())
        {
            self.state.items = vec![symbols::error_item(error)];
            self.state.symbol_rows.clear();
            self.state.symbol_matches = 0;
            return;
        }
        let found = index.symbols();
        let (order, total) = khala_core::symbols::rank(&found, query, symbols::MAX_ROWS);
        let (items, rows) = symbols::convert_symbols(&found, &order, &self.symbol_roots);
        drop(found);
        self.state.items = items;
        self.state.symbol_rows = rows;
        self.state.symbol_matches = total;
        if self.state.selected >= self.state.items.len() {
            self.state.selected = 0;
            self.state.visible_offset = 0;
        }
    }

    /// Symbol search: switches to content search for the selected symbol's
    /// name as a whole word (its usages). Returns whether it did.
    pub fn search_usages(&mut self) -> bool {
        if !matches!(self.state.mode, AppMode::SymbolSearch { .. }) {
            return false;
        }
        let Some(row) = self.state.symbol_rows.get(self.state.selected) else {
            return false;
        };
        self.state.input = format!("#{}", usages_regex(&row.name));
        self.state.cursor = self.state.input.len();
        self.state.history_navigation = None;
        self.on_input_changed();
        true
    }

    pub fn handle(&mut self, input: Input) -> Vec<FrontendRequest> {
        let selected_before = self.state.selected;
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
        if matches!(self.state.mode, AppMode::GitLens { .. }) {
            git::skip_headers(&mut self.state, selected_before);
            let max = self.state.max_visible_items;
            layout::adjust_visible_range(&mut self.state, max);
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
        let pick = match command {
            // A custom source item, run from its actions or the list
            Command::Source(_) => self.selected_key(),
            _ => picks::command_key(
                command,
                &self.state.mode,
                &self.state.items,
                self.state.selected,
            ),
        };
        let result = process_command(command, &self.config);
        if result.is_ok()
            && let Some(key) = pick
        {
            self.record_pick(&key);
        }
        match result {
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
        // Back from a source item's actions: to the source search
        if matches!(self.state.mode, AppMode::FileSearch { .. })
            && sources::route(&self.state.input, self.sources.defs()).is_some()
        {
            self.on_input_changed();
            return;
        }
        if matches!(self.state.mode, AppMode::FileSearch { .. }) {
            self.show_file_results();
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
        // Leaving symbol search or the git lens, also for content search
        if !input.starts_with(':') {
            self.state.symbol_rows.clear();
        }
        if !input.starts_with('@') {
            self.state.git_rows.clear();
        }
        if let Some(query) = input.strip_prefix('#') {
            self.ranker.pause();
            self.state.mode = AppMode::ContentSearch {
                query: query.to_owned(),
            };
            if query != self.grep_query || self.state.last_grep_update.is_none() {
                self.grep_query = query.to_owned();
                self.state.items.clear();
                self.state.grep_rows.clear();
                self.state.last_grep_update = None;
                let roots: Vec<PathBuf> = self.index_roots.iter().cloned().collect();
                self.grep.search(query, &roots);
            }
            self.items_are_files = false;
            return;
        }
        // Leaving content search
        if !self.grep_query.is_empty() || self.state.last_grep_update.is_some() {
            self.grep.stop();
            self.grep_query.clear();
            self.state.last_grep_update = None;
            self.state.grep_rows.clear();
        }
        if let Some(query) = input.strip_prefix(':') {
            self.ranker.pause();
            self.state.mode = AppMode::SymbolSearch {
                query: query.to_owned(),
            };
            if self.symbols.is_none() {
                self.symbols = Some(SymbolIndex::start(
                    &self.symbol_roots,
                    Arc::clone(&self.notify),
                ));
                self.state.last_symbol_status = None;
            }
            self.refresh_symbol_items();
            self.items_are_files = false;
            return;
        }
        if let Some(query) = input.strip_prefix('@') {
            self.enter_git_lens(query);
            return;
        }
        // File results keep theirs until the next ones come
        if !self.items_are_files {
            self.state.source_rows.clear();
        }
        self.state.source_summary = None;
        if let Some(route) = sources::route(&input, self.sources.defs()) {
            self.ranker.pause();
            for &i in &route.sources {
                self.sources.ensure(i);
            }
            self.state.mode = AppMode::SourceSearch {
                query: route.query.to_owned(),
                source: route.source.clone(),
            };
            {
                let dir = self.sources_dir();
                sources::show_search(
                    &mut self.state,
                    &self.sources,
                    &route,
                    &|key, score| boost(&self.picks, || key.to_owned(), score),
                    &dir,
                );
            }
            self.items_are_files = false;
        } else if let Some(query) = input.strip_prefix('>') {
            self.ranker.pause();
            self.state.mode = AppMode::CommandSearch {
                query: query.to_owned(),
            };
            let query_lower = fuzzy::lowercase_query(query);
            let picks = &self.picks;
            self.state.items = rank_all(&self.global_actions, |item| {
                let score = fuzzy::score(
                    format!("{}{}", item.title, item.description).as_bytes(),
                    &query_lower,
                )?;
                Some(boost(
                    picks,
                    || khala_core::frecency::command_key(&item.title),
                    score,
                ))
            });
            self.items_are_files = false;
        } else if let Some(query) = input.strip_prefix('!') {
            self.ranker.pause();
            self.state.mode = AppMode::AppSearch {
                query: query.to_owned(),
            };
            let query_lower = fuzzy::lowercase_query(query);
            let picks = &self.picks;
            let ranked = rank_top_n(
                &self.desktop_apps,
                |app| {
                    let score = fuzzy::score(
                        format!("{}{}", app.name, app.description).as_bytes(),
                        &query_lower,
                    )?;
                    Some(boost(
                        picks,
                        || khala_core::frecency::app_key(&app.name),
                        score,
                    ))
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

    /// The git lens: refreshed on entering it, filtered while typing in it
    fn enter_git_lens(&mut self, query: &str) {
        self.ranker.pause();
        let entering = !matches!(self.state.mode, AppMode::GitLens { .. });
        self.state.mode = AppMode::GitLens {
            query: query.to_owned(),
        };
        self.items_are_files = false;
        if entering {
            self.git_generation = self.git.refresh(&self.git_dir);
        }
        self.refresh_git_items();
    }

    /// Rebuilds the git lens items from the last update (none yet: empty)
    fn refresh_git_items(&mut self) {
        let AppMode::GitLens { query } = &self.state.mode else {
            return;
        };
        let (items, rows) = match &self.state.last_git_update {
            Some(update) => git::convert_git_update(update, query),
            None => (Vec::new(), Vec::new()),
        };
        self.state.items = items;
        self.state.git_rows = rows;
        let selected = self.state.selected;
        git::skip_headers(&mut self.state, selected);
    }

    /// Whether a git lens refresh is still running
    pub fn git_loading(&self) -> bool {
        self.state
            .last_git_update
            .as_ref()
            .is_none_or(|u| u.generation != self.git_generation)
    }

    /// Stages the selected change if it has unstaged parts, else unstages
    /// it; the lens refreshes after. Returns whether there was a change to
    /// (un)stage.
    pub fn git_toggle_stage(&mut self) -> bool {
        if !matches!(self.state.mode, AppMode::GitLens { .. }) {
            return false;
        }
        let Some(git::GitRow::Change { root, change }) =
            self.state.git_rows.get(self.state.selected)
        else {
            return false;
        };
        self.git_generation = self.git.toggle_stage(root, change);
        true
    }

    /// Takes the latest git lens update, if it's the one awaited
    fn poll_git(&mut self) -> bool {
        let Some(update) = self.git_results.take() else {
            return false;
        };
        if update.generation != self.git_generation {
            return false;
        }
        // Keep the selected row across a refresh (after staging) if it's
        // still there
        let selected_text = self
            .state
            .git_rows
            .get(self.state.selected)
            .map(git::row_text);
        self.state.last_git_update = Some(update);
        if !matches!(self.state.mode, AppMode::GitLens { .. }) {
            return false;
        }
        self.refresh_git_items();
        if let Some(text) = selected_text
            && let Some(i) = self
                .state
                .git_rows
                .iter()
                .position(|r| !r.is_header() && git::row_text(r) == text)
        {
            self.state.selected = i;
        }
        let max = self.state.max_visible_items;
        layout::adjust_visible_range(&mut self.state, max);
        true
    }

    /// Stops the scan, clears the index and scans again
    fn reload_index(&mut self) {
        if let Some(indexer) = self.indexer.take() {
            indexer.stop_and_join();
        }
        self.index.clear();
        self.state.items.clear();
        self.state.last_file_update = None;
        self.indexer = Some(start_indexer(
            &self.config,
            &self.index_roots,
            self.dirs_only,
            &self.index,
        ));
        // Symbols are indexed again on the next `:`
        self.symbols = None;
        self.state.last_symbol_status = None;
        self.ranker
            .update_request(self.file_query.clone(), self.required_count());
    }

    /// Takes the latest ranker and content search updates, if any, and
    /// applies them to the state. Returns whether the state changed (the
    /// frontend should redraw).
    pub fn poll_results(&mut self) -> bool {
        let grep_changed =
            self.poll_grep() | self.poll_symbols() | self.poll_git() | self.poll_sources();
        let Some(update) = self.results.take() else {
            return grep_changed;
        };
        if update.query != self.file_query
            || update.kinds != self.state.kinds
            || !matches!(self.state.mode, AppMode::FileSearch { .. })
        {
            return grep_changed;
        }
        self.state.last_file_update = Some(update);
        self.show_file_results();
        self.items_are_files = true;
        true
    }

    /// Takes the latest symbol indexing status and ranks what's there so far
    fn poll_symbols(&mut self) -> bool {
        let Some(status) = self.symbols.as_ref().and_then(SymbolIndex::take_status) else {
            return false;
        };
        self.state.last_symbol_status = Some(status);
        if !matches!(self.state.mode, AppMode::SymbolSearch { .. }) {
            // The status line may still show it
            return false;
        }
        self.refresh_symbol_items();
        true
    }

    /// The last file results as items, with the mixed-in source items
    fn show_file_results(&mut self) {
        let Some(update) = &self.state.last_file_update else {
            self.state.items.clear();
            self.state.source_rows.clear();
            return;
        };
        let files = files::convert_file_results(&update.results, &self.path_roots());
        let scores: Vec<f32> = update.results.iter().map(|r| r.score).collect();
        let picks = &self.picks;
        let (items, rows) = sources::mix(
            files,
            &scores,
            &self.sources,
            // Source items are neither files nor directories
            if self.state.kinds == khala_core::ranker::Kinds::All {
                &self.state.input
            } else {
                ""
            },
            &|key, score| boost(picks, || key.to_owned(), score),
        );
        self.state.items = items;
        self.state.source_rows = rows;
    }

    /// Shows source lists that changed, in source search or mixed into
    /// file search
    fn poll_sources(&mut self) -> bool {
        if !self.sources.take_changed() {
            return false;
        }
        match &self.state.mode {
            AppMode::SourceSearch { .. } => {
                let input = self.state.input.clone();
                if let Some(route) = sources::route(&input, self.sources.defs()) {
                    let dir = self.sources_dir();
                    sources::show_search(
                        &mut self.state,
                        &self.sources,
                        &route,
                        &|key, score| boost(&self.picks, || key.to_owned(), score),
                        &dir,
                    );
                }
                true
            }
            AppMode::FileSearch { query } if self.items_are_files && !query.is_empty() => {
                self.show_file_results();
                true
            }
            _ => false,
        }
    }

    /// Where the user's custom sources go: `sources/` next to the config
    fn sources_dir(&self) -> PathBuf {
        self.config
            .config_path
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join("sources")
    }

    /// Custom source items: the definitions and what they've listed
    pub fn sources(&self) -> &Sources {
        &self.sources
    }

    /// Takes the latest content search update, if it's for the current
    /// content query
    fn poll_grep(&mut self) -> bool {
        let Some(update) = self.grep_results.take() else {
            return false;
        };
        if !matches!(self.state.mode, AppMode::ContentSearch { .. })
            || update.query != self.grep_query
        {
            return false;
        }
        self.state.last_grep_update = Some(update);
        self.refresh_grep_items();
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
        state.source_rows.clear();
        state.source_summary = None;
        self.items_are_files = true;
        self.file_query.clear();
        // `refresh=0` sources list again for the next activation
        self.sources.activate();
        ensure_mixed(&self.sources);
        // Picks age while hidden, and another khala may have added some
        if let Some(picks) = &mut self.picks {
            picks.reload();
            self.ranker.set_boosts(picks.boosts());
        }
        self.ranker
            .update_request(String::new(), self.required_count());
        self.ranker.resume();
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// Counts a pick of `key` (see `khala_core::frecency` for the key
    /// formats) and ranks with the new boosts. Does nothing with frecency
    /// off.
    pub fn record_pick(&mut self, key: &str) {
        if let Some(picks) = &mut self.picks {
            picks.record(key);
            self.ranker.set_boosts(picks.boosts());
        }
    }

    /// Counts a pick of a file or directory, for frontends that act on
    /// files themselves (the TUI's shell integration)
    pub fn record_path_pick(&mut self, path: &Path) {
        if let Some(key) = khala_core::frecency::file_key(path) {
            self.record_pick(&key);
        }
    }

    /// Removes the selected item from the pick log and ranks without it.
    /// Whether it was in the log.
    pub fn forget_selected(&mut self) -> bool {
        let Some(key) = self.selected_key() else {
            return false;
        };
        let Some(picks) = &mut self.picks else {
            return false;
        };
        let known = picks.forget(&key);
        self.ranker.set_boosts(picks.boosts());
        // App and command results are ranked here, not by the ranker
        if known
            && matches!(
                self.state.mode,
                AppMode::AppSearch { .. }
                    | AppMode::CommandSearch { .. }
                    | AppMode::SourceSearch { .. }
            )
        {
            let selected = self.state.selected;
            self.on_input_changed();
            self.state.selected = selected.min(self.state.items.len().saturating_sub(1));
            let max = self.state.max_visible_items;
            layout::adjust_visible_range(&mut self.state, max);
        }
        known
    }

    /// The key the selected item is remembered by: a custom source item's
    /// own key, else what [`picks::item_key`] says
    pub fn selected_key(&self) -> Option<String> {
        if let AppMode::SourceMenu { row, .. } = &self.state.mode {
            return Some(row.key.clone());
        }
        if let Some(key) = self.state.item_key(self.state.selected) {
            return Some(key.to_owned());
        }
        let item = self.state.selected_item()?;
        picks::item_key(&self.state.mode, item)
    }

    /// Whether `item` is in the pick log (it was picked before), in the
    /// current mode. False with frecency off.
    pub fn is_picked(&self, item: &Item) -> bool {
        self.picks.as_ref().is_some_and(|picks| {
            picks::item_key(&self.state.mode, item).is_some_and(|key| picks.is_known(&key))
        })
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
            | AppMode::CommandSearch { query }
            | AppMode::SymbolSearch { query }
            | AppMode::GitLens { query }
            | AppMode::SourceSearch { query, .. } => Some(fuzzy::lowercase_query(query)),
            // A regex, not a fuzzy query: the preview marks the line instead
            AppMode::ContentSearch { .. }
            | AppMode::ContextMenu { .. }
            | AppMode::SourceMenu { .. }
            | AppMode::Error => None,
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

/// Starts the sources that are mixed into file search: they're needed at once
fn ensure_mixed(sources: &Sources) {
    for (i, def) in sources.defs().iter().enumerate() {
        if def.mix {
            sources.ensure(i);
        }
    }
}

/// `score` with the frecency boost for `key()`, if frecency is on
fn boost(picks: &Option<picks::Picks>, key: impl FnOnce() -> String, score: f32) -> f32 {
    match picks {
        Some(picks) => picks.apply(key, score),
        None => score,
    }
}

/// Items ordered by score (best first), all matching ones
fn rank_all(items: &[Item], score: impl Fn(&Item) -> Option<f32>) -> Vec<Item> {
    rank_top_n(items, score, items.len())
        .into_iter()
        .map(|(i, _)| items[i].clone())
        .collect()
}

/// Symbol search indexes the `--root` directories when given. Otherwise it
/// indexes the project khala was started in (the enclosing git repository,
/// or the directory itself), not the configured index roots: those are often
/// `/` or `~`, where ctags would run for minutes and drown the project's
/// symbols in everyone else's.
fn symbol_roots(explicit: Option<&BTreeSet<PathBuf>>, cwd: &Path) -> Vec<PathBuf> {
    if let Some(roots) = explicit.filter(|r| !r.is_empty()) {
        return roots.iter().cloned().collect();
    }
    let project = cwd
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(cwd);
    vec![project.to_path_buf()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_roots_prefer_explicit_roots_then_the_enclosing_repo() {
        let tmp = std::env::temp_dir().join(format!("khala-symroots-{}", std::process::id()));
        let nested = tmp.join("repo/src/deep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(tmp.join("repo/.git")).unwrap();

        assert_eq!(symbol_roots(None, &nested), vec![tmp.join("repo")]);
        let explicit = BTreeSet::from([tmp.join("elsewhere")]);
        assert_eq!(
            symbol_roots(Some(&explicit), &nested),
            vec![tmp.join("elsewhere")]
        );
        let outside = tmp.join("plain");
        std::fs::create_dir_all(&outside).unwrap();
        // No repository between `plain` and the temp dir's own ancestors is
        // only true if the temp dir isn't inside one; skip the check then.
        if !tmp.ancestors().any(|d| d.join(".git").exists()) {
            assert_eq!(symbol_roots(None, &outside), vec![outside.clone()]);
        }
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
