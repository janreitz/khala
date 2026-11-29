//! Runs the scripts in `rust/goldens/state/scripts` and compares every block
//! of the C++ transcripts (see `rust/goldens/README.md`).

use khala_app::update::{Event, handle_input};
use khala_app::{AppMode, Input, ScrollDirection, State};
use khala_core::actions::{Command, Item};
use khala_core::config::Config;
use khala_core::keys::KeyCombo;
use std::path::{Path, PathBuf};

fn goldens() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../goldens/state")
}

fn initial_state(background: bool) -> State {
    let history = ["first", "second", "third"].map(String::from).to_vec();
    let mut state = State::new(history, background);
    state.max_visible_items = 10;
    for i in 0..30 {
        let name = format!("/nonexistent/khala-golden/file_{i:02}.txt");
        let path = PathBuf::from(&name);
        state.items.push(Item {
            title: format!("\u{1f4c4} {name}"),
            description: String::new(),
            path: Some(path.clone()),
            command: Command::OpenFile(path),
            hotkey: None,
        });
    }
    state
}

fn steps(step: &str) -> Vec<Input> {
    if let Some(text) = step.strip_prefix("Text:") {
        text.chars().map(|c| Input::Text(c.to_string())).collect()
    } else if let Some(name) = step.strip_prefix("Key:") {
        vec![Input::Key(
            name.parse::<KeyCombo>()
                .unwrap_or_else(|e| panic!("bad key step {step}: {e}")),
        )]
    } else if step == "Scroll:Up" {
        vec![Input::Scroll(ScrollDirection::Up)]
    } else if step == "Scroll:Down" {
        vec![Input::Scroll(ScrollDirection::Down)]
    } else if step == "Hotkey" {
        vec![Input::GlobalHotkey]
    } else {
        panic!("bad step {step}")
    }
}

fn command_index(c: &Command) -> usize {
    match c {
        Command::Noop => 0,
        Command::OpenFile(_) => 1,
        Command::OpenDirectory(_) => 2,
        Command::RemoveFile(_) => 3,
        Command::RemoveFileRecursive(_) => 4,
        Command::CopyPathToClipboard(_) => 5,
        Command::CopyContentToClipboard(_) => 6,
        Command::ReloadIndex => 7,
        Command::CopyIsoTimestamp => 8,
        Command::CopyUnixTimestamp => 9,
        Command::CopyUuid => 10,
        Command::Custom(_) => 11,
        // Rust-only: content search matches
        Command::OpenFileAt { .. } => 12,
        // Rust-only: the git lens and custom sources
        Command::CopyText(_) => 13,
        Command::Source(_) => 14,
    }
}

fn event_name(e: &Event) -> String {
    match e {
        Event::InputChanged => "InputChanged".into(),
        Event::SelectionChanged => "SelectionChanged".into(),
        Event::CursorPositionChanged => "CursorPositionChanged".into(),
        Event::ActionRequested(c) => format!("ActionRequested({})", command_index(c)),
        Event::ContextMenuToggled => "ContextMenuToggled".into(),
        Event::ViewportChanged => "ViewportChanged".into(),
        Event::ExitRequested => "ExitRequested".into(),
        Event::VisibilityToggleRequested => "VisibilityToggleRequested".into(),
    }
}

fn mode_desc(mode: &AppMode) -> String {
    match mode {
        AppMode::FileSearch { query } => format!("FileSearch:{query}"),
        AppMode::ContextMenu { selected_file, .. } => {
            format!("ContextMenu:{}", selected_file.display())
        }
        AppMode::AppSearch { query } => format!("AppSearch:{query}"),
        AppMode::CommandSearch { query } => format!("CommandSearch:{query}"),
        // Rust-only: the `#` prefix
        AppMode::ContentSearch { query } => format!("ContentSearch:{query}"),
        AppMode::SymbolSearch { query } => format!("SymbolSearch:{query}"),
        // Rust-only: the `@` prefix
        AppMode::GitLens { query } => format!("GitLens:{query}"),
        AppMode::SourceSearch { query, .. } => format!("SourceSearch:{query}"),
        AppMode::SourceMenu { title, .. } => format!("SourceMenu:{title}"),
        AppMode::Error => "Error".into(),
    }
}

fn block(step: &str, events: &[String], state: &State) -> String {
    let selected = if state.selected >= state.items.len() {
        "none".to_owned()
    } else {
        state.selected.to_string()
    };
    let history = state
        .history_navigation
        .as_ref()
        .map_or("none".to_owned(), |n| n.index.to_string());
    format!(
        "step={step}\nevents={}\ninput={}\ncursor={}\nmode={}\nselected={selected}\n\
         visible_offset={}\nitems={}\nfirst_item={}\nhistory_index={history}\n",
        events.join(","),
        state.input,
        state.cursor,
        mode_desc(&state.mode),
        state.visible_offset,
        state.items.len(),
        state.items.first().map_or("", |i| i.title.as_str()),
    )
}

#[test]
fn transcripts_match_cpp() {
    // The transcripts assume the C++ defaults, notably quit hotkey Ctrl+Q
    let config = Config::default();
    let mut count = 0;
    for entry in std::fs::read_dir(goldens().join("scripts")).unwrap() {
        let script = entry.unwrap().path();
        if script.extension().is_none_or(|e| e != "txt") {
            continue;
        }
        let name = script.file_stem().unwrap().to_str().unwrap().to_owned();
        let mut background = false;
        let mut lines = Vec::new();
        for line in std::fs::read_to_string(&script).unwrap().lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line == "background" {
                background = true;
            } else {
                lines.push(line.to_owned());
            }
        }
        let mut state = initial_state(background);
        let mut actual = Vec::new();
        for step in &lines {
            let mut names = Vec::new();
            for input in steps(step) {
                names.extend(
                    handle_input(&mut state, &input, &config)
                        .iter()
                        .map(event_name),
                );
            }
            actual.push(block(step, &names, &state));
        }
        let expected = std::fs::read_to_string(goldens().join(format!("{name}.transcript")))
            .unwrap_or_else(|e| panic!("{name}.transcript: {e}"));
        let expected: Vec<&str> = expected.trim_end().split("\n\n").collect();
        assert_eq!(expected.len(), actual.len(), "{name}: block count");
        for (i, (e, a)) in expected.iter().zip(&actual).enumerate() {
            assert_eq!(
                e.trim_end(),
                a.trim_end(),
                "{name}: block {i} (step {})",
                lines[i]
            );
        }
        count += 1;
    }
    assert!(count >= 7, "found only {count} scripts");
}
