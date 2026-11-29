//! Shell integration: instead of running the chosen action, report it on
//! stdout for a zle widget (or a script) to apply.
//!
//! Only the shell can change its own command line or working directory, so
//! khala-tui prints what to do and the widget in `shell/khala.zsh` does it.
//! With `--emit` the output is a header line naming the action, then the
//! payload:
//!
//! ```text
//! insert          payload goes into the command line at the cursor
//! <text>
//!
//! run             payload replaces the command line and is executed, so it
//! <command line>  lands in the shell history like a typed command
//! ```
//!
//! With `--print` only the chosen path is printed, for `$(khala-tui --print)`.
//!
//! The bindings apply to file and directory results in file search; every
//! other key (Tab for the action menu, `>` commands, ...) works as usual.
//! A custom source item's action is emitted as `run` with its variables
//! filled in (`ssh "$ID"` becomes `ssh staging-db`), so it lands in the
//! history too; `--print` prints the item's URL or id.

use khala_app::{AppMode, Input, MouseButton, State};
use khala_core::actions::Command;
use khala_core::keys::{Key, KeyCombo, Modifiers};
use khala_core::sources::SourceCommand;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    /// Run actions like the GUI does
    Run,
    /// Report the chosen action with a header line, for the zle widget
    Emit,
    /// Print only the chosen path
    Print,
}

/// What the user picked, and how they want to use it
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Enter (or a click, or Ctrl+digit): put the path into the command line
    Insert(PathBuf),
    /// Alt+Enter: cd to the directory, or to a file's parent
    Cd(PathBuf),
    /// Ctrl+E: open in `$EDITOR`, at the line of a content search match
    Edit(PathBuf, Option<u64>),
    /// Text to put into the command line (the git lens: a commit hash)
    Text(String),
    /// A command line to run (the git lens: `git switch <branch>`)
    Command(String),
    /// A custom source item's action (Enter, a click or Ctrl+digit on it,
    /// or "Run" in its actions)
    Source(SourceCommand),
}

/// The custom source action an input runs, if any: in every mode, since
/// the item's actions offer it too
pub fn source_command_for(input: &Input, state: &State) -> Option<SourceCommand> {
    let index = match *input {
        Input::Key(combo) if combo == KeyCombo::new(Key::Enter, Modifiers::NONE) => state.selected,
        Input::Key(combo) => state.visible_offset + ctrl_digit_index(combo)?,
        Input::ClickItem {
            index,
            button: MouseButton::Primary,
        } => index,
        _ => return None,
    };
    match &state.items.get(index)?.command {
        Command::Source(command) => Some(command.clone()),
        _ => None,
    }
}

impl Pick {
    /// The file or directory the pick acts on: for a cd, the directory
    /// (a file's parent). `None` for picks that aren't paths (a commit
    /// hash, a command line, a custom source's action).
    pub fn target(&self) -> Option<PathBuf> {
        match self {
            Pick::Cd(path) if !path.is_dir() => Some(path.parent().unwrap_or(path).to_path_buf()),
            Pick::Insert(path) | Pick::Cd(path) | Pick::Edit(path, _) => Some(path.clone()),
            Pick::Text(_) | Pick::Command(_) | Pick::Source(_) => None,
        }
    }
}

/// The pick an input makes in emit/print mode, if any. `None` means the
/// input goes to the app as usual.
pub fn pick_for(input: &Input, state: &State) -> Option<Pick> {
    if let Some(command) = source_command_for(input, state) {
        return Some(Pick::Source(command));
    }
    if matches!(state.mode, AppMode::GitLens { .. }) {
        return crate::git_lens::pick_for(input, state);
    }
    if !matches!(
        state.mode,
        AppMode::FileSearch { .. }
            | AppMode::ContentSearch { .. }
            | AppMode::SymbolSearch { .. }
            | AppMode::SourceSearch { .. }
    ) {
        return None;
    }
    let path_at = |index: usize| state.items.get(index)?.path.clone();
    match *input {
        Input::Key(combo) => {
            if let Some(visible) = ctrl_digit_index(combo) {
                return path_at(state.visible_offset + visible).map(Pick::Insert);
            }
            let selected = path_at(state.selected)?;
            if combo == KeyCombo::new(Key::Enter, Modifiers::NONE) {
                Some(Pick::Insert(selected))
            } else if combo == KeyCombo::new(Key::Enter, Modifiers::ALT) {
                Some(Pick::Cd(selected))
            } else if combo == KeyCombo::new(Key::Letter('e'), Modifiers::CTRL) {
                let line = match state.items[state.selected].command {
                    Command::OpenFileAt { line, .. } => Some(line),
                    _ => None,
                };
                Some(Pick::Edit(selected, line))
            } else {
                None
            }
        }
        Input::ClickItem {
            index,
            button: MouseButton::Primary,
        } => path_at(index).map(Pick::Insert),
        _ => None,
    }
}

/// Ctrl+1..9,0 pick the 1st..10th visible item, as they run it in the GUI
pub(crate) fn ctrl_digit_index(combo: KeyCombo) -> Option<usize> {
    if combo.modifiers != Modifiers::CTRL {
        return None;
    }
    match combo.key {
        Key::Digit(0) => Some(9),
        Key::Digit(n @ 1..=9) => Some(usize::from(n) - 1),
        _ => None,
    }
}

/// The text to print on stdout for `pick`. `cwd` makes paths below it
/// relative; `editor` is `$EDITOR`.
pub fn render(pick: &Pick, mode: OutputMode, cwd: Option<&Path>, editor: Option<&str>) -> String {
    match (pick, mode) {
        (Pick::Text(text) | Pick::Command(text), OutputMode::Print) => return format!("{text}\n"),
        (Pick::Text(text), _) => return format!("insert\n{text} "),
        (Pick::Command(command), _) => return format!("run\n{command}"),
        _ => {}
    }
    let target = match pick {
        Pick::Text(_) | Pick::Command(_) => unreachable!("rendered above"),
        Pick::Source(command) if mode == OutputMode::Print => {
            return format!("{}\n", command.value());
        }
        Pick::Source(command) => return format!("run\n{}", command.command_line()),
        Pick::Insert(_) | Pick::Cd(_) | Pick::Edit(..) => {
            pick.target().expect("path picks have a target")
        }
    };
    if mode == OutputMode::Print {
        return format!("{}\n", target.display());
    }
    let arg = shell_quote(&relative_to(&target, cwd));
    match pick {
        // Trailing space to type the next argument, like fzf's Ctrl+T
        Pick::Insert(_) => format!("insert\n{arg} "),
        Pick::Cd(_) => format!("run\ncd -- {arg}"),
        Pick::Text(_) | Pick::Command(_) => unreachable!("rendered above"),
        Pick::Edit(_, line) => {
            let editor = editor.map(str::trim).filter(|e| !e.is_empty());
            // `+N` goes to line N in vi, vim, nvim, nano, emacs, micro, ...
            let at = line.map(|l| format!(" +{l}")).unwrap_or_default();
            format!("run\n{}{at} {arg}", editor.unwrap_or("vi"))
        }
        Pick::Source(_) => unreachable!("handled above"),
    }
}

/// `path` relative to `cwd` if it lies below it (`.` for `cwd` itself),
/// else unchanged
fn relative_to(path: &Path, cwd: Option<&Path>) -> String {
    match cwd.and_then(|cwd| path.strip_prefix(cwd).ok()) {
        Some(rel) if rel.as_os_str().is_empty() => ".".to_owned(),
        Some(rel) => rel.to_string_lossy().into_owned(),
        None => path.to_string_lossy().into_owned(),
    }
}

/// POSIX shell quoting: bare if every character is safe, otherwise single
/// quotes with embedded `'` written as `'\''`
pub fn shell_quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_-./+,:@%=".contains(c);
    // A leading `=` or `~` would be expanded by zsh
    if !s.is_empty() && s.chars().all(safe) && !s.starts_with('=') {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use khala_core::actions::Item;

    fn file_item(path: &str) -> Item {
        Item {
            title: path.into(),
            description: String::new(),
            path: Some(path.into()),
            command: Command::OpenFile(path.into()),
            hotkey: None,
        }
    }

    fn state_with(paths: &[&str]) -> State {
        let mut state = State::new(vec![], false);
        state.items = paths.iter().map(|p| file_item(p)).collect();
        state
    }

    fn key(k: Key, m: Modifiers) -> Input {
        Input::Key(KeyCombo::new(k, m))
    }

    #[test]
    fn keys_pick_the_selected_file() {
        let mut state = state_with(&["/a", "/b"]);
        state.selected = 1;
        let b = PathBuf::from("/b");
        assert_eq!(
            pick_for(&key(Key::Enter, Modifiers::NONE), &state),
            Some(Pick::Insert(b.clone()))
        );
        assert_eq!(
            pick_for(&key(Key::Enter, Modifiers::ALT), &state),
            Some(Pick::Cd(b.clone()))
        );
        assert_eq!(
            pick_for(&key(Key::Letter('e'), Modifiers::CTRL), &state),
            Some(Pick::Edit(b, None))
        );
        assert_eq!(pick_for(&key(Key::Tab, Modifiers::NONE), &state), None);
        assert_eq!(pick_for(&Input::Text("x".into()), &state), None);
    }

    #[test]
    fn clicks_and_ctrl_digits_pick_that_row() {
        let mut state = state_with(&["/a", "/b", "/c"]);
        state.visible_offset = 1;
        assert_eq!(
            pick_for(&key(Key::Digit(2), Modifiers::CTRL), &state),
            Some(Pick::Insert("/c".into()))
        );
        assert_eq!(pick_for(&key(Key::Digit(3), Modifiers::CTRL), &state), None);
        let click = |button| Input::ClickItem { index: 0, button };
        assert_eq!(
            pick_for(&click(MouseButton::Primary), &state),
            Some(Pick::Insert("/a".into()))
        );
        assert_eq!(pick_for(&click(MouseButton::Secondary), &state), None);
    }

    #[test]
    fn content_matches_edit_at_their_line() {
        let mut state = state_with(&[]);
        state.mode = AppMode::ContentSearch { query: "x".into() };
        state.items.push(Item {
            command: Command::OpenFileAt {
                path: "/a.rs".into(),
                line: 7,
            },
            ..file_item("/a.rs")
        });
        assert_eq!(
            pick_for(&key(Key::Letter('e'), Modifiers::CTRL), &state),
            Some(Pick::Edit("/a.rs".into(), Some(7)))
        );
        assert_eq!(
            pick_for(&key(Key::Enter, Modifiers::NONE), &state),
            Some(Pick::Insert("/a.rs".into()))
        );
    }

    #[test]
    fn only_file_results_in_file_search_are_picked() {
        let mut state = state_with(&["/a"]);
        state.mode = AppMode::CommandSearch {
            query: String::new(),
        };
        assert_eq!(pick_for(&key(Key::Enter, Modifiers::NONE), &state), None);

        let mut state = state_with(&[]);
        state.items.push(Item {
            path: None,
            ..file_item("x")
        });
        assert_eq!(pick_for(&key(Key::Enter, Modifiers::NONE), &state), None);
    }

    #[test]
    fn source_actions_are_emitted_as_commands() {
        let command = SourceCommand {
            key: "source:ssh:db".into(),
            shell_cmd: "ssh \"$ID\"".into(),
            shell: "sh".into(),
            env: vec![("ID".into(), "staging db".into())],
        };
        let mut state = state_with(&["/a"]);
        state.mode = AppMode::SourceSearch {
            query: String::new(),
            source: None,
        };
        state.items.push(Item {
            path: None,
            command: Command::Source(command.clone()),
            ..file_item("db")
        });
        // Paths are still inserted
        assert_eq!(
            pick_for(&key(Key::Enter, Modifiers::NONE), &state),
            Some(Pick::Insert("/a".into()))
        );
        state.selected = 1;
        let pick = pick_for(&key(Key::Enter, Modifiers::NONE), &state).unwrap();
        assert_eq!(pick, Pick::Source(command.clone()));
        assert_eq!(
            render(&pick, OutputMode::Emit, None, None),
            "run\nssh 'staging db'"
        );
        assert_eq!(render(&pick, OutputMode::Print, None, None), "staging db\n");
        // Also from its actions menu, and by Ctrl+digit
        state.mode = AppMode::Error;
        assert_eq!(
            source_command_for(&key(Key::Digit(2), Modifiers::CTRL), &state),
            Some(command)
        );
        assert_eq!(
            source_command_for(&key(Key::Tab, Modifiers::NONE), &state),
            None
        );
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("src/main.rs"), "src/main.rs");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote("$HOME"), "'$HOME'");
        assert_eq!(shell_quote("~x"), "'~x'");
        assert_eq!(shell_quote("=ls"), "'=ls'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn emit_output() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let file = cwd.join("src/my main.rs");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "").unwrap();
        let emit = |pick, editor| render(&pick, OutputMode::Emit, Some(cwd), editor);

        assert_eq!(
            emit(Pick::Insert(file.clone()), None),
            "insert\n'src/my main.rs' "
        );
        assert_eq!(emit(Pick::Cd(file.clone()), None), "run\ncd -- src");
        assert_eq!(emit(Pick::Cd(cwd.join("src")), None), "run\ncd -- src");
        assert_eq!(emit(Pick::Cd(cwd.to_path_buf()), None), "run\ncd -- .");
        assert_eq!(
            emit(Pick::Edit(file.clone(), None), Some("nvim -p")),
            "run\nnvim -p 'src/my main.rs'"
        );
        assert_eq!(
            emit(Pick::Edit(file.clone(), Some(42)), Some("nvim")),
            "run\nnvim +42 'src/my main.rs'"
        );
        assert_eq!(
            emit(Pick::Edit(file.clone(), None), Some(" ")),
            "run\nvi 'src/my main.rs'"
        );
        // Outside cwd paths stay absolute
        let outside = render(
            &Pick::Insert("/etc/hosts".into()),
            OutputMode::Emit,
            Some(cwd),
            None,
        );
        assert_eq!(outside, "insert\n/etc/hosts ");
    }

    #[test]
    fn text_and_command_picks() {
        let text = Pick::Text("abc1234".into());
        let command = Pick::Command("git switch main".into());
        assert_eq!(
            render(&text, OutputMode::Emit, None, None),
            "insert\nabc1234 "
        );
        assert_eq!(
            render(&command, OutputMode::Emit, None, None),
            "run\ngit switch main"
        );
        assert_eq!(render(&text, OutputMode::Print, None, None), "abc1234\n");
    }

    #[test]
    fn print_output_is_the_bare_absolute_target() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a b.txt");
        std::fs::write(&file, "").unwrap();
        let print = |pick| render(&pick, OutputMode::Print, Some(dir.path()), None);
        assert_eq!(
            print(Pick::Insert(file.clone())),
            format!("{}\n", file.display())
        );
        assert_eq!(print(Pick::Cd(file)), format!("{}\n", dir.path().display()));
    }
}
