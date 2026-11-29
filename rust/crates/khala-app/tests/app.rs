//! App-level tests. They use temp dirs for history and index roots, and
//! never touch the user's config, history or desktop.

use khala_app::{App, AppMode, AppOptions, FrontendRequest, Input, MouseButton};
use khala_core::actions::Command;
use khala_core::apps::ApplicationInfo;
use khala_core::config::Config;
use khala_core::keys::{Key, KeyCombo, Modifiers};
use khala_core::platform::path_bytes;
use khala_core::ranker::{FileResult, Notify, ResultUpdate};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

fn key(k: Key) -> Input {
    Input::Key(KeyCombo::new(k, Modifiers::NONE))
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.handle(Input::Text(c.to_string()));
    }
}

fn app_info(name: &str, description: &str, exec: &str) -> ApplicationInfo {
    ApplicationInfo {
        name: name.into(),
        description: description.into(),
        exec_command: exec.into(),
        app_info_path: PathBuf::new(),
    }
}

struct Fixture {
    app: App,
    wakeups: mpsc::Receiver<()>,
    dir: tempfile::TempDir,
}

impl Fixture {
    #[cfg(unix)]
    fn history_path(&self) -> PathBuf {
        self.dir.path().join("history.txt")
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    /// Calls `poll_results` on every wakeup until `done` holds
    fn wait_until(&mut self, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(&self.app) {
            assert!(Instant::now() < deadline, "timed out");
            if self.wakeups.recv_timeout(Duration::from_millis(50)).is_ok() {
                self.app.poll_results();
            }
        }
    }

    /// Makes `path` the only file search result for `query` (lowercased)
    fn inject_result(&mut self, path: &std::path::Path, query: &str) {
        // The real ranker may overwrite the slot with its own (empty) update
        // for the same query, so write again until ours is the one taken.
        for _ in 0..100 {
            self.app.results_slot().write(ResultUpdate {
                results: vec![FileResult {
                    path: path_bytes(path).to_vec(),
                    score: 1.0,
                }],
                query: query.into(),
                total_matches: 1,
                ..Default::default()
            });
            if self.app.poll_results() && self.app.state().items.len() == 1 {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("could not inject a result");
    }
}

fn fixture(
    background: bool,
    quit_on_action: bool,
    files: &[&str],
    apps: Vec<ApplicationInfo>,
) -> Fixture {
    fixture_with(background, quit_on_action, files, apps, |_| {})
}

/// `files` are created below the index root of the fixture
fn fixture_with(
    background: bool,
    quit_on_action: bool,
    files: &[&str],
    apps: Vec<ApplicationInfo>,
    tweak: impl FnOnce(&mut Config),
) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    for f in files {
        let p = root.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "x").unwrap();
    }
    let mut config = Config {
        index_roots: [root].into(),
        quit_on_action,
        ..Config::default()
    };
    tweak(&mut config);
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let notify: Notify = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let app = App::new(
        config,
        AppOptions {
            background_mode_active: background,
            history_path: Some(dir.path().join("history.txt")),
            picks_path: None,
            desktop_apps: Some(apps),
            startup_errors: vec![],
            index_roots: None,
            empty_query_lists_all: false,
            dirs_only: false,
            relative_paths: false,
            group_matches: false,
            git_dir: Some(dir.path().to_path_buf()),
            sources_cache_dir: Some(dir.path().join("sources-cache")),
        },
        notify,
    );
    Fixture {
        app,
        wakeups: rx,
        dir,
    }
}

#[test]
fn command_search_ranks_global_actions() {
    let mut f = fixture(false, true, &[], vec![]);
    type_text(&mut f.app, ">uuid");
    let state = f.app.state();
    assert_eq!(
        state.mode,
        AppMode::CommandSearch {
            query: "uuid".into()
        }
    );
    assert_eq!(state.items[0].title, "Copy UUID");
    assert_eq!(f.app.highlight_query(), Some(b"uuid".to_vec()));
    // Without a query everything is listed
    for _ in 0..4 {
        f.app.handle(key(Key::Backspace));
    }
    assert!(f.app.state().items.len() >= 4);
    // Removing the prefix goes back to file search
    f.app.handle(key(Key::Backspace));
    assert_eq!(
        f.app.state().mode,
        AppMode::FileSearch {
            query: String::new()
        }
    );
    assert!(f.app.state().items.is_empty());
    f.app.shutdown();
}

#[test]
fn app_search_lists_matching_apps() {
    let apps = vec![
        app_info("Firefox", "Web Browser", "firefox %u"),
        app_info("Terminal", "Shell", "xterm"),
    ];
    let mut f = fixture(false, true, &[], apps);
    type_text(&mut f.app, "!FIRE");
    let state = f.app.state();
    assert_eq!(
        state.mode,
        AppMode::AppSearch {
            query: "FIRE".into()
        }
    );
    assert_eq!(state.items.len(), 1);
    assert_eq!(state.items[0].title, "Firefox");
    match &state.items[0].command {
        Command::Custom(c) => {
            assert_eq!(c.shell_cmd, "firefox %u");
            assert_eq!(c.shell, Config::default().default_shell);
            assert!(c.path.is_none());
        }
        other => panic!("{other:?}"),
    }
    // Empty app query lists everything
    for _ in 0..4 {
        f.app.handle(key(Key::Backspace));
    }
    assert_eq!(f.app.state().items.len(), 2);
    f.app.shutdown();
}

#[cfg(unix)]
#[test]
fn failing_command_enters_error_mode_until_next_key() {
    let apps = vec![app_info("Broken", "", "true")];
    let mut f = fixture_with(false, true, &[], apps, |c| {
        c.default_shell = "/nonexistent/khala-shell".into();
    });
    type_text(&mut f.app, "!bro");
    assert_eq!(f.app.state().items.len(), 1);
    let requests = f.app.handle(key(Key::Enter));
    assert!(requests.is_empty(), "{requests:?}");
    assert!(f.app.state().has_errors());
    assert!(f.app.state().items[0].title.starts_with('\u{26a0}'));
    assert!(f.app.state().selected_item().is_none());
    // Any key dismisses the errors and keeps the input
    f.app.handle(key(Key::Down));
    assert!(!f.app.state().has_errors());
    assert_eq!(f.app.state().input, "!bro");
    // The mode is derived from the prefix again
    assert!(matches!(f.app.state().mode, AppMode::AppSearch { .. }));
    assert_eq!(f.app.state().items[0].title, "Broken");
    f.app.shutdown();
}

#[test]
fn startup_errors_enter_error_mode() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        index_roots: [dir.path().join("none")].into(),
        ..Config::default()
    };
    let app = App::new(
        cfg,
        AppOptions {
            history_path: Some(dir.path().join("h.txt")),
            desktop_apps: Some(vec![]),
            startup_errors: vec!["bad config".into()],
            ..Default::default()
        },
        Arc::new(|| {}),
    );
    assert!(app.state().has_errors());
    assert_eq!(app.state().items[0].title, "\u{26a0} bad config");
    // Dismissing them into file search doesn't leave the error items behind
    let mut app = app;
    app.handle(key(Key::Down));
    assert!(matches!(app.state().mode, AppMode::FileSearch { .. }));
    assert!(app.state().items.is_empty());
    app.shutdown();
}

/// Runs the Open action on a result file with `editor = true`, which exits 0
/// without doing anything
#[cfg(unix)]
fn run_action_on_result(background: bool, quit_on_action: bool) -> (Fixture, Vec<FrontendRequest>) {
    let mut f = fixture_with(background, quit_on_action, &[], vec![], |c| {
        c.editor = "true".into();
    });
    let file = f.dir.path().join("target.txt");
    std::fs::write(&file, "x").unwrap();
    type_text(&mut f.app, "Target");
    f.inject_result(&file, "target");
    let requests = f.app.handle(key(Key::Enter));
    (f, requests)
}

#[cfg(unix)]
#[test]
fn action_pushes_history_and_saves_it_on_shutdown() {
    let (f, requests) = run_action_on_result(false, false);
    assert!(requests.is_empty());
    assert_eq!(f.app.state().history, ["Target"]);
    let history = f.history_path();
    f.app.shutdown();
    assert_eq!(std::fs::read_to_string(history).unwrap(), "Target\n");
}

#[cfg(unix)]
#[test]
fn quit_on_action_quits_or_hides() {
    let (f, requests) = run_action_on_result(false, true);
    assert_eq!(requests, [FrontendRequest::Quit]);
    f.app.shutdown();
    let (f, requests) = run_action_on_result(true, true);
    assert_eq!(requests, [FrontendRequest::Hide]);
    f.app.shutdown();
}

#[test]
fn context_menu_restores_cached_results() {
    let mut f = fixture(false, false, &[], vec![]);
    let file = f.dir.path().join("target.txt");
    std::fs::write(&file, "x").unwrap();
    type_text(&mut f.app, "target");
    f.inject_result(&file, "target");
    f.app.handle(key(Key::Tab));
    assert!(matches!(f.app.state().mode, AppMode::ContextMenu { .. }));
    assert_eq!(f.app.state().items[0].title, "Open File");
    assert_eq!(f.app.highlight_query(), None);
    f.app.handle(key(Key::Down));
    f.app.handle(key(Key::Left));
    assert_eq!(f.app.state().items.len(), 1);
    assert!(f.app.state().items[0].title.ends_with("target.txt"));
    assert_eq!(f.app.state().selected, 0);
    f.app.shutdown();
}

#[test]
fn escape_quits_or_toggles() {
    let mut f = fixture(false, true, &[], vec![]);
    assert_eq!(f.app.handle(key(Key::Escape)), [FrontendRequest::Quit]);
    // Without background mode the global hotkey does nothing
    assert!(f.app.handle(Input::GlobalHotkey).is_empty());
    assert_eq!(
        f.app
            .handle(Input::Key(KeyCombo::new(Key::Letter('q'), Modifiers::CTRL))),
        [FrontendRequest::Quit]
    );
    f.app.shutdown();
    let mut f = fixture(true, true, &[], vec![]);
    assert_eq!(
        f.app.handle(key(Key::Escape)),
        [FrontendRequest::ToggleVisibility]
    );
    assert_eq!(
        f.app.handle(Input::GlobalHotkey),
        [FrontendRequest::ToggleVisibility]
    );
    f.app.shutdown();
}

#[test]
fn on_hidden_resets_state() {
    let mut f = fixture(true, true, &[], vec![]);
    type_text(&mut f.app, ">uuid");
    f.app.handle(key(Key::Down));
    f.app.on_hidden();
    let s = f.app.state();
    assert_eq!(s.input, "");
    assert_eq!(s.cursor, 0);
    assert_eq!(s.selected, 0);
    assert_eq!(s.visible_offset, 0);
    assert_eq!(
        s.mode,
        AppMode::FileSearch {
            query: String::new()
        }
    );
    assert!(s.history_navigation.is_none());
    assert!(s.items.is_empty());
    assert_eq!(f.app.file_query(), "");
    f.app.shutdown();
}

#[test]
fn poll_results_ignores_stale_updates() {
    let mut f = fixture(false, true, &[], vec![]);
    type_text(&mut f.app, "Abc");
    assert_eq!(f.app.file_query(), "abc");
    // Let the ranker finish with whatever it computes, then drop it
    std::thread::sleep(Duration::from_millis(100));
    f.app.poll_results();
    let file = f.dir.path().join("hit.txt");
    std::fs::write(&file, "x").unwrap();
    let update = |query: &str| ResultUpdate {
        results: vec![FileResult {
            path: path_bytes(&file).to_vec(),
            score: 1.0,
        }],
        query: query.into(),
        total_matches: 1,
        ..Default::default()
    };
    f.app.results_slot().write(update("ab"));
    assert!(!f.app.poll_results());
    assert!(f.app.state().items.is_empty());
    f.app.results_slot().write(update("abc"));
    assert!(f.app.poll_results());
    assert_eq!(f.app.state().items.len(), 1);
    assert!(f.app.state().items[0].title.ends_with("hit.txt"));
    assert_eq!(
        f.app.state().last_file_update.as_ref().unwrap().query,
        "abc"
    );
    f.app.shutdown();
}

#[test]
fn updates_outside_file_search_are_dropped() {
    let mut f = fixture(false, true, &[], vec![]);
    // The file query stays "" while in command search
    type_text(&mut f.app, ">x");
    std::thread::sleep(Duration::from_millis(50));
    f.app.poll_results();
    let file = f.dir.path().join("hit.txt");
    std::fs::write(&file, "x").unwrap();
    f.app.results_slot().write(ResultUpdate {
        results: vec![FileResult {
            path: path_bytes(&file).to_vec(),
            score: 1.0,
        }],
        query: String::new(),
        ..Default::default()
    });
    assert!(!f.app.poll_results());
    assert!(f.app.state().items.iter().all(|i| i.path.is_none()));
    f.app.shutdown();
}

#[test]
fn hover_and_click_items() {
    let mut f = fixture(false, false, &[], vec![]);
    type_text(&mut f.app, ">");
    assert!(f.app.state().items.len() >= 4);
    f.app.handle(Input::HoverItem(2));
    assert_eq!(f.app.state().selected, 2);
    // Out of range hover is ignored
    f.app.handle(Input::HoverItem(99));
    assert_eq!(f.app.state().selected, 2);
    // Secondary click outside file search selects but opens no menu
    f.app.handle(Input::ClickItem {
        index: 1,
        button: MouseButton::Secondary,
    });
    assert_eq!(f.app.state().selected, 1);
    assert!(matches!(f.app.state().mode, AppMode::CommandSearch { .. }));
    f.app.shutdown();
}

#[test]
fn viewport_sets_max_visible_items_and_scrolls_selection_into_view() {
    let apps: Vec<_> = (0..30)
        .map(|i| app_info(&format!("App{i:02}"), "", "true"))
        .collect();
    let mut f = fixture(false, true, &[], apps);
    f.app.handle(Input::Viewport {
        max_visible_items: 7,
    });
    assert_eq!(f.app.state().max_visible_items, 7);
    type_text(&mut f.app, "!app");
    for _ in 0..10 {
        f.app.handle(key(Key::Down));
    }
    assert_eq!(f.app.state().selected, 10);
    assert_eq!(f.app.state().visible_offset, 4);
    f.app.shutdown();
}

#[test]
fn shutdown_does_not_wait_for_scan() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        index_roots: [PathBuf::from(if cfg!(windows) { "C:\\" } else { "/usr" })].into(),
        ..Config::default()
    };
    let app = App::new(
        config,
        AppOptions {
            history_path: Some(dir.path().join("h.txt")),
            desktop_apps: Some(vec![]),
            ..Default::default()
        },
        Arc::new(|| {}),
    );
    let start = Instant::now();
    app.shutdown();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(dir.path().join("h.txt").exists());
}

#[test]
fn file_search_end_to_end() {
    let mut f = fixture(
        false,
        true,
        &["alpha/readme.md", "alpha/other.txt", "beta/notes.txt"],
        vec![],
    );
    // Matching runs on the full path, so the temp dir prefix can make other
    // entries match too (on Windows, `...\AppData\Local\Temp\...` contains
    // r-e-a-d-m-e). The file itself must rank first.
    type_text(&mut f.app, "readme");
    f.wait_until(|app| {
        app.state()
            .items
            .first()
            .is_some_and(|i| i.title.ends_with("readme.md"))
    });
    let items = &f.app.state().items;
    let result_count = items.len();
    let separator = std::path::MAIN_SEPARATOR;
    assert!(items[0].title.starts_with("\u{1f4c4} "));
    assert!(
        items[0]
            .title
            .ends_with(&format!("alpha{separator}readme.md"))
    );
    assert!(items[0].description.starts_with('-'));

    // Context menu and back
    f.app.handle(key(Key::Tab));
    assert!(matches!(f.app.state().mode, AppMode::ContextMenu { .. }));
    assert_eq!(f.app.state().items[0].title, "Open File");
    f.app.handle(key(Key::Left));
    assert_eq!(f.app.state().items.len(), result_count);
    assert!(f.app.state().items[0].title.ends_with("readme.md"));

    // A new query replaces the results
    for _ in 0..6 {
        f.app.handle(key(Key::Backspace));
    }
    type_text(&mut f.app, "notes");
    f.wait_until(|app| {
        app.state()
            .items
            .first()
            .is_some_and(|i| i.title.ends_with("notes.txt"))
    });
    f.app.shutdown();
}

#[test]
fn reload_index_picks_up_new_files() {
    let mut f = fixture(false, false, &["one.txt"], vec![]);
    type_text(&mut f.app, "qqzx");
    f.wait_until(|app| app.state().last_file_update.is_some());
    assert!(f.app.state().items.is_empty());
    std::fs::write(f.root().join("qqzx.txt"), "x").unwrap();
    // `>reload` + Return, then back to the file query
    f.app.on_hidden();
    type_text(&mut f.app, ">reload");
    assert_eq!(f.app.state().items[0].title, "Reload Index");
    assert!(f.app.handle(key(Key::Enter)).is_empty());
    f.app.on_hidden();
    type_text(&mut f.app, "qqzx");
    f.wait_until(|app| {
        app.state()
            .items
            .first()
            .is_some_and(|i| i.title.ends_with("qqzx.txt"))
    });
    f.app.shutdown();
}

#[test]
fn index_roots_option_replaces_the_configured_roots() {
    let dir = tempfile::tempdir().unwrap();
    let configured = dir.path().join("configured");
    let other = dir.path().join("other");
    for (root, file) in [
        (&configured, "qqzx-configured.txt"),
        (&other, "qqzx-other.txt"),
    ] {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join(file), "x").unwrap();
    }
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let mut f = Fixture {
        app: App::new(
            Config {
                index_roots: [configured.clone()].into(),
                ..Config::default()
            },
            AppOptions {
                history_path: Some(dir.path().join("history.txt")),
                desktop_apps: Some(vec![]),
                index_roots: Some([other].into()),
                ..Default::default()
            },
            Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            }),
        ),
        wakeups: rx,
        dir,
    };
    type_text(&mut f.app, "qqzx");
    f.wait_until(|app| {
        app.state()
            .items
            .first()
            .is_some_and(|i| i.title.ends_with("qqzx-other.txt"))
    });
    assert_eq!(f.app.state().items.len(), 1);
    // The override isn't written back into the config
    assert_eq!(f.app.config().index_roots, [configured].into());
    f.app.shutdown();
}

#[test]
fn relative_paths_toggle_at_once() {
    let mut f = fixture(false, false, &["sub/qqzx.txt"], vec![]);
    type_text(&mut f.app, "qqzx");
    f.wait_until(|app| !app.state().items.is_empty());
    let title = |app: &App| app.state().items[0].title.clone();
    // Absolute: more than the relative path. The index canonicalizes its
    // roots, so on Windows the prefix may differ from `f.root()` (8.3 names)
    let below_root = format!(
        "{}{}",
        std::path::MAIN_SEPARATOR,
        std::path::Path::new("sub").join("qqzx.txt").display()
    );
    assert!(title(&f.app).ends_with(&below_root), "{}", title(&f.app));
    f.app.set_relative_paths(true);
    let rel = format!(
        "\u{1f4c4} {}",
        std::path::Path::new("sub").join("qqzx.txt").display()
    );
    assert_eq!(title(&f.app), rel);
    // The path itself stays absolute
    let path = f.app.state().items[0].path.clone().unwrap();
    assert!(
        path.is_absolute() && path.ends_with("sub/qqzx.txt"),
        "{path:?}"
    );
    // New results come relative too
    type_text(&mut f.app, ".");
    f.wait_until(|app| {
        app.file_query() == "qqzx."
            && app
                .state()
                .last_file_update
                .as_ref()
                .is_some_and(|u| u.query == "qqzx.")
    });
    assert_eq!(title(&f.app), rel);
    f.app.set_relative_paths(false);
    assert!(title(&f.app).ends_with(&below_root));
    f.app.shutdown();
}

#[test]
fn hash_prefix_searches_contents_with_rg() {
    if std::process::Command::new("rg")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("rg not installed, skipping");
        return;
    }
    let mut f = fixture(false, false, &["notes.txt"], vec![]);
    std::fs::write(f.root().join("code.rs"), "fn main() {}\n// zqneedle here\n").unwrap();
    f.app.set_relative_paths(true);
    type_text(&mut f.app, "#zqneedle");
    assert!(matches!(f.app.state().mode, AppMode::ContentSearch { .. }));
    f.wait_until(|app| {
        app.state()
            .last_grep_update
            .as_ref()
            .is_some_and(|u| u.done)
    });
    let items = &f.app.state().items;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "code.rs:2  // zqneedle here");
    assert_eq!(
        items[0].command,
        Command::OpenFileAt {
            path: f.root().join("code.rs"),
            line: 2
        }
    );

    // Back to file search: the content results go
    for _ in 0.."#zqneedle".len() {
        f.app.handle(key(Key::Backspace));
    }
    type_text(&mut f.app, "notes");
    assert!(matches!(f.app.state().mode, AppMode::FileSearch { .. }));
    assert!(f.app.state().last_grep_update.is_none());
    f.wait_until(|app| {
        app.state()
            .items
            .first()
            .is_some_and(|i| i.title.ends_with("notes.txt"))
    });
    f.app.shutdown();
}

#[test]
fn colon_prefix_searches_symbols_with_ctags() {
    let mut f = fixture(false, false, &["notes.txt"], vec![]);
    std::fs::write(
        f.root().join("code.rs"),
        "pub struct Zqwidget {\n    size: u32,\n}\n\npub fn zqwidget_new() {}\n",
    )
    .unwrap();
    f.app.set_relative_paths(true);
    type_text(&mut f.app, ":zqwidget");
    assert!(matches!(f.app.state().mode, AppMode::SymbolSearch { .. }));
    f.wait_until(|app| {
        app.state()
            .last_symbol_status
            .as_ref()
            .is_some_and(|s| s.done)
    });
    let status = f.app.state().last_symbol_status.clone().unwrap();
    if let Some(error) = status.error {
        // No universal-ctags here: the error says how to get it
        eprintln!("universal-ctags not usable, only checking the error: {error}");
        assert!(error.contains("universal-ctags"), "{error}");
        assert!(f.app.state().items[0].title.contains("universal-ctags"));
        assert!(f.app.state().symbol_rows.is_empty());
        f.app.shutdown();
        return;
    }
    let rows = &f.app.state().symbol_rows;
    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["Zqwidget", "zqwidget_new"]);
    // Symbols come from the directory khala started in (the fixture's
    // git_dir), not the configured index root, and show relative to it
    assert_eq!(
        (rows[0].shown.as_str(), rows[0].hit.line),
        ("root/code.rs", 1)
    );
    assert_eq!(
        f.app.state().items[1].command,
        Command::OpenFileAt {
            path: f.root().join("code.rs"),
            line: 5
        }
    );

    // ctrl+u's job: content search for the name as a word
    assert!(f.app.search_usages());
    assert_eq!(f.app.state().input, r"#\bZqwidget\b");
    assert!(matches!(f.app.state().mode, AppMode::ContentSearch { .. }));
    assert!(f.app.state().symbol_rows.is_empty());

    // Back to symbols: the index is kept, ranked at once
    f.app.handle(key(Key::Home));
    for _ in 0..r"#\bZqwidget\b".len() {
        f.app.handle(key(Key::Delete));
    }
    type_text(&mut f.app, ":zqwidget_");
    assert_eq!(f.app.state().symbol_rows.len(), 1);
    f.app.shutdown();
}

/// Runs git in `dir` ignoring the user's and system's config
fn git_in(dir: &std::path::Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn git_lens_lists_the_repository() {
    let mut f = fixture(false, false, &["tracked.txt"], vec![]);
    let repo = f.dir.path().to_path_buf();
    if !git_in(&repo, &["init", "-q"]) {
        eprintln!("git not usable, skipping");
        return;
    }
    assert!(git_in(&repo, &["add", "root/tracked.txt"]));
    assert!(git_in(&repo, &["commit", "-q", "-m", "Add tracked"]));
    std::fs::write(f.root().join("tracked.txt"), "changed\n").unwrap();

    type_text(&mut f.app, "@");
    assert_eq!(
        f.app.state().mode,
        AppMode::GitLens {
            query: String::new()
        }
    );
    f.wait_until(|app| !app.git_loading());
    let titles: Vec<String> = f
        .app
        .state()
        .items
        .iter()
        .map(|i| i.title.clone())
        .collect();
    assert!(titles[0].starts_with("CHANGES"), "{titles:?}");
    assert!(
        titles.contains(&"M root/tracked.txt".to_owned()),
        "{titles:?}"
    );
    assert!(
        titles.iter().any(|t| t.ends_with(" Add tracked")),
        "{titles:?}"
    );
    assert!(titles.contains(&"* main".to_owned()), "{titles:?}");
    // The header isn't selected
    assert_eq!(f.app.state().selected, 1);

    // Filtering doesn't run git again
    type_text(&mut f.app, "add trac");
    let titles: Vec<&str> = f
        .app
        .state()
        .items
        .iter()
        .map(|i| i.title.as_str())
        .collect();
    assert_eq!(titles[0], "RECENT COMMITS (1)");
    assert_eq!(f.app.state().selected, 1);
    assert!(matches!(
        f.app.state().items[1].command,
        Command::CopyText(_)
    ));

    // Staging refreshes: the change is now staged
    for _ in 0.."add trac".len() {
        f.app.handle(key(Key::Backspace));
    }
    type_text(&mut f.app, "tracked");
    assert!(f.app.git_toggle_stage());
    f.wait_until(|app| !app.git_loading());
    let staged = match &f.app.state().git_rows[f.app.state().selected] {
        khala_app::git::GitRow::Change { change, .. } => change.clone(),
        other => panic!("{other:?}"),
    };
    assert!(staged.is_staged() && !staged.is_unstaged(), "{staged:?}");
    f.app.shutdown();
}

#[test]
fn git_lens_outside_a_repository_says_so() {
    let mut f = fixture(false, false, &[], vec![]);
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    // The temp directory could be inside a repository after all
    let inside = std::process::Command::new("git")
        .arg("-C")
        .arg(f.dir.path())
        .args(["rev-parse", "--git-dir"])
        .output()
        .is_ok_and(|o| o.status.success());
    if inside {
        return;
    }
    type_text(&mut f.app, "@");
    f.wait_until(|app| !app.git_loading());
    let items = &f.app.state().items;
    assert_eq!(items.len(), 1);
    assert!(
        items[0].title.contains("not a git repository"),
        "{}",
        items[0].title
    );
    f.app.shutdown();
}

#[cfg(unix)]
fn source(name: &str, text: &str) -> khala_core::sources::SourceDef {
    khala_core::sources::parse_source(name, text, "sh", &mut Vec::new()).unwrap()
}

/// Two sources: `ssh` hosts (prefix `ssh`, mixed into file search) and a
/// project with a path
#[cfg(unix)]
fn source_fixture() -> Fixture {
    fixture_with(false, true, &["staging.tfvars"], vec![], |config| {
        config.sources = vec![
            source(
                "proj",
                "title=Projects\ntag=proj\nlist_cmd=printf '%s\\n' '{\"title\":\"infra-stage\",\"path\":\"/nonexistent/infra-stage\"}'\n",
            ),
            source(
                "ssh",
                "title=ssh\nprefix=ssh\nmix=true\naction=ssh \"$ID\"\n\
                 list_cmd=printf '%s\\n' '{\"title\":\"staging-db\",\"id\":\"db\",\"url\":\"u\"}' bad '{\"title\":\"prod-web\"}'\n",
            ),
        ];
    })
}

#[cfg(unix)]
#[test]
fn sources_are_searched_by_prefix() {
    let mut f = source_fixture();
    type_text(&mut f.app, ";");
    f.wait_until(|app| {
        app.state().items.len() == 3
            && app
                .state()
                .source_summary
                .as_ref()
                .is_some_and(|s| !s.running)
    });
    let state = f.app.state();
    assert_eq!(
        state.mode,
        AppMode::SourceSearch {
            query: String::new(),
            source: None
        }
    );
    assert_eq!(state.source_summary.as_ref().unwrap().skipped, 1);
    let titles: Vec<_> = state.items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["infra-stage", "staging-db", "prod-web"]);
    assert_eq!(state.item_key(1), Some("source:ssh:db"));
    // A path item is a file
    assert_eq!(
        state.items[0].command,
        Command::OpenFile("/nonexistent/infra-stage".into())
    );

    // The prefix picks one source; the rest is the query
    type_text(&mut f.app, "ssh stg");
    let state = f.app.state();
    assert_eq!(
        state.mode,
        AppMode::SourceSearch {
            query: "stg".into(),
            source: Some("ssh".into())
        }
    );
    assert_eq!(state.items.len(), 1);
    let Command::Source(cmd) = &state.items[0].command else {
        panic!("{:?}", state.items[0].command)
    };
    assert_eq!(cmd.command_line(), "ssh db");

    // Tab: its actions; Left: back to the search
    f.app.handle(key(Key::Tab));
    let state = f.app.state();
    assert!(matches!(state.mode, AppMode::SourceMenu { .. }));
    let menu: Vec<_> = state.items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(menu, ["Run", "Copy Title", "Copy URL", "Copy ID"]);
    assert_eq!(state.items[3].command, Command::CopyText("db".into()));
    f.app.handle(key(Key::Left));
    assert!(matches!(f.app.state().mode, AppMode::SourceSearch { .. }));
    assert_eq!(f.app.state().items.len(), 1);
}

#[cfg(unix)]
#[test]
fn mixed_sources_join_file_search() {
    let mut f = source_fixture();
    type_text(&mut f.app, "stag");
    f.wait_until(|app| app.state().items.len() == 2);
    let state = f.app.state();
    let keys: Vec<_> = (0..2).map(|i| state.item_key(i)).collect();
    // One file, and the ssh host (projects aren't mixed)
    assert!(keys.contains(&Some("source:ssh:db")), "{keys:?}");
    assert!(keys.contains(&None), "{keys:?}");
    assert!(
        state
            .items
            .iter()
            .any(|i| i.title.contains("staging.tfvars"))
    );
}

#[cfg(unix)]
fn pick_log(f: &Fixture) -> String {
    std::fs::read_to_string(f.dir.path().join("pick_log.txt")).unwrap_or_default()
}

#[cfg(unix)]
#[test]
fn picked_apps_rank_higher_until_forgotten() {
    let apps = vec![
        app_info("Term A", "", "true"),
        app_info("Term B", "", "true"),
    ];
    let mut f = fixture(false, false, &[], apps);
    let titles =
        |app: &App| -> Vec<String> { app.state().items.iter().map(|i| i.title.clone()).collect() };
    type_text(&mut f.app, "!term");
    assert_eq!(titles(&f.app), ["Term A", "Term B"]);
    assert!(!f.app.is_picked(&f.app.state().items[1]));
    f.app.handle(key(Key::Down));
    assert!(f.app.handle(key(Key::Enter)).is_empty());
    assert!(pick_log(&f).contains("\tapp:Term B\n"), "{}", pick_log(&f));
    f.app.handle(key(Key::Backspace));
    type_text(&mut f.app, "m");
    assert_eq!(titles(&f.app), ["Term B", "Term A"]);
    assert!(f.app.is_picked(&f.app.state().items[0]));

    // Forgetting re-ranks at once
    assert!(f.app.forget_selected());
    assert_eq!(titles(&f.app), ["Term A", "Term B"]);
    assert!(!pick_log(&f).contains("Term B"));
    assert!(!f.app.forget_selected());
    f.app.shutdown();
}

#[cfg(unix)]
#[test]
fn picked_files_rank_higher_in_file_search() {
    let mut f = fixture_with(false, false, &["a/notes.txt", "b/notes.txt"], vec![], |c| {
        c.editor = "true".into();
    });
    type_text(&mut f.app, "notes.txt");
    f.wait_until(|app| app.state().items.len() == 2);
    // Equal scores: the second is whichever was indexed later
    let second = f.app.state().items[1].path.clone().unwrap();
    f.app.handle(key(Key::Down));
    assert!(f.app.handle(key(Key::Enter)).is_empty());
    assert!(pick_log(&f).contains(&format!("\t{}\n", second.display())));

    // The next query is ranked with the boost
    f.app.handle(key(Key::Backspace));
    f.wait_until(|app| {
        app.state().items.len() == 2 && app.state().items[0].path.as_ref() == Some(&second)
    });
    assert!(f.app.is_picked(&f.app.state().items[0]));
    assert!(!f.app.is_picked(&f.app.state().items[1]));
    f.app.shutdown();
}

#[cfg(unix)]
#[test]
fn frecency_off_remembers_nothing() {
    let apps = vec![app_info("Term A", "", "true")];
    let mut f = fixture_with(false, false, &[], apps, |c| c.frecency = false);
    type_text(&mut f.app, "!term");
    f.app.handle(key(Key::Enter));
    f.app.record_path_pick(std::path::Path::new("/x"));
    assert!(!f.app.forget_selected());
    assert!(!f.dir.path().join("pick_log.txt").exists());
    f.app.shutdown();
}

#[cfg(unix)]
#[test]
fn picked_source_items_rank_first_until_forgotten() {
    let mut f = source_fixture();
    // As if prod-web had been picked before (running it would start ssh)
    f.app.record_pick("source:ssh:prod-web");
    type_text(&mut f.app, ";");
    let titles =
        |app: &App| -> Vec<String> { app.state().items.iter().map(|i| i.title.clone()).collect() };
    f.wait_until(|app| {
        app.state().items.len() == 3
            && app
                .state()
                .source_summary
                .as_ref()
                .is_some_and(|s| !s.running)
    });
    assert_eq!(titles(&f.app), ["prod-web", "infra-stage", "staging-db"]);
    assert_eq!(f.app.selected_key().as_deref(), Some("source:ssh:prod-web"));

    // Also with a query that matches both ssh hosts about as well
    type_text(&mut f.app, "ssh ");
    assert_eq!(titles(&f.app), ["prod-web", "staging-db"]);

    assert!(f.app.forget_selected());
    assert_eq!(titles(&f.app), ["staging-db", "prod-web"]);
    assert!(!pick_log(&f).contains("prod-web"));
    f.app.shutdown();
}

#[test]
fn source_search_without_sources_says_where_they_go() {
    let mut f = fixture(false, false, &[], vec![]);
    type_text(&mut f.app, ";");
    let items = &f.app.state().items;
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(
        items[0].title.starts_with("No custom sources yet"),
        "{}",
        items[0].title
    );
    assert!(items[0].title.contains("sources"), "{}", items[0].title);
    f.app.shutdown();
}

#[test]
fn kinds_limit_file_search_to_files_or_dirs() {
    use khala_core::ranker::Kinds;
    let mut f = fixture(false, true, &["alpha/beta.txt", "alpha.txt"], vec![]);
    let names = |app: &App| -> Vec<String> {
        let mut names: Vec<String> = app
            .state()
            .items
            .iter()
            .map(|i| i.title.rsplit(['/', '\\']).next().unwrap().to_owned())
            .collect();
        names.sort();
        names
    };
    type_text(&mut f.app, "alpha");
    f.wait_until(|app| names(app) == ["alpha", "alpha.txt", "beta.txt"]);
    f.app.set_kinds(Kinds::Dirs);
    f.wait_until(|app| names(app) == ["alpha"]);
    f.app.set_kinds(Kinds::Files);
    f.wait_until(|app| names(app) == ["alpha.txt", "beta.txt"]);
    // A late update of other kinds is dropped
    let mut stale = f.app.state().last_file_update.clone().unwrap();
    stale.kinds = Kinds::Dirs;
    stale.results.truncate(1);
    f.app.results_slot().write(stale);
    f.app.poll_results();
    assert_eq!(names(&f.app), ["alpha.txt", "beta.txt"]);
    f.app.shutdown();
}

/// The scan reports paths below the canonical root, so a root given through
/// a symlink (or, on Windows, an 8.3 short name) is stripped as that
#[cfg(unix)]
#[test]
fn relative_paths_below_a_symlinked_root() {
    let mut f = fixture_with(false, false, &["sub/qqzx.txt"], vec![], |config| {
        let link = config.index_roots.first().unwrap().with_file_name("link");
        std::os::unix::fs::symlink(config.index_roots.first().unwrap(), &link).unwrap();
        config.index_roots = [link].into();
    });
    f.app.set_relative_paths(true);
    type_text(&mut f.app, "qqzx");
    f.wait_until(|app| !app.state().items.is_empty());
    assert_eq!(f.app.state().items[0].title, "\u{1f4c4} sub/qqzx.txt");
    f.app.shutdown();
}
