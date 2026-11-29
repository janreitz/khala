//! The pure input layer: input in, state change and high-level events out.
//!
//! Ports `ui::handle_user_input` and `handle_keyboard_input` from
//! `src/ui.cpp` one to one; [`crate::App::handle`] calls this, then reacts to
//! the events (the part `src/launcher.cpp` does in C++: mode switching by
//! prefix, ranker requests, running commands, `adjust_visible_range` on
//! selection changes).
//!
//! Tested against the transcripts in `rust/goldens/state/`, which run the
//! C++ `handle_user_input` on scripted inputs. Like the C++, this layer does
//! not call `adjust_visible_range` itself.
//!
//! Deviation: the cursor moves by characters, not bytes, so non-ASCII input
//! can't be split. The C++ moves by bytes and only accepts ASCII text input;
//! this accepts any printable text. The transcripts only use ASCII.

use crate::input::{Input, MouseButton, ScrollDirection};
use crate::state::{AppMode, HistoryNavigation, State};
use khala_core::actions::{Command, make_file_actions};
use khala_core::config::Config;
use khala_core::keys::{Key, KeyCombo, Modifiers};

/// Ports `ui::Event`
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    InputChanged,
    SelectionChanged,
    CursorPositionChanged,
    ActionRequested(Command),
    ContextMenuToggled,
    ViewportChanged,
    ExitRequested,
    VisibilityToggleRequested,
}

/// Applies `input` to `state`, returning the resulting events in order.
pub fn handle_input(state: &mut State, input: &Input, config: &Config) -> Vec<Event> {
    match input {
        Input::Key(combo) => handle_key(state, *combo, config),
        Input::Text(text) => handle_text(state, text),
        Input::HoverItem(index) => {
            if *index < state.items.len() && state.selected != *index {
                state.selected = *index;
                vec![Event::SelectionChanged]
            } else {
                vec![]
            }
        }
        Input::ClickItem { index, button } => {
            let mut events = Vec::new();
            if *index >= state.items.len() {
                return events;
            }
            if state.selected != *index {
                state.selected = *index;
                events.push(Event::SelectionChanged);
            }
            match button {
                MouseButton::Primary => {
                    events.push(Event::ActionRequested(state.items[*index].command.clone()));
                }
                MouseButton::Secondary => {
                    if try_open_context_menu(state, config) {
                        events.push(Event::ContextMenuToggled);
                    }
                }
            }
            events
        }
        Input::Scroll(direction) => handle_scroll(state, *direction),
        Input::GlobalHotkey => vec![Event::VisibilityToggleRequested],
        Input::Viewport { max_visible_items } => {
            let max = (*max_visible_items).max(1);
            if state.max_visible_items != max {
                state.max_visible_items = max;
                vec![Event::ViewportChanged]
            } else {
                vec![]
            }
        }
    }
}

fn handle_scroll(state: &mut State, direction: ScrollDirection) -> Vec<Event> {
    let mut events = Vec::new();
    if state.items.is_empty() {
        return events;
    }
    let max_offset = state.items.len().saturating_sub(state.max_visible_items);
    match direction {
        ScrollDirection::Up => {
            if state.visible_offset > 0 {
                state.visible_offset -= 1;
                events.push(Event::ViewportChanged);
                if state.selected >= state.visible_offset + state.max_visible_items {
                    state.selected = state.visible_offset + state.max_visible_items - 1;
                    events.push(Event::SelectionChanged);
                }
            }
        }
        ScrollDirection::Down => {
            if state.visible_offset < max_offset {
                state.visible_offset += 1;
                events.push(Event::ViewportChanged);
                if state.selected < state.visible_offset {
                    state.selected = state.visible_offset;
                    events.push(Event::SelectionChanged);
                }
            }
        }
    }
    events
}

/// Any input in error mode dismisses the errors
fn clear_errors(state: &mut State) {
    state.mode = AppMode::FileSearch {
        query: state.input.clone(),
    };
}

/// Opens the context menu for the selected file item (file search only)
fn try_open_context_menu(state: &mut State, config: &Config) -> bool {
    if !matches!(
        state.mode,
        AppMode::FileSearch { .. } | AppMode::SourceSearch { .. }
    ) {
        return false;
    }
    let Some(item) = state.selected_item() else {
        return false;
    };
    let Some(path) = item.path.clone() else {
        // Custom source items without a path have their own actions
        return crate::sources::try_open_menu(state);
    };
    let title = item.title.clone();
    state.items = make_file_actions(&path, config);
    state.selected = 0;
    state.mode = AppMode::ContextMenu {
        title,
        selected_file: path,
    };
    true
}

/// Ctrl+1..9,0 select the 1st..10th visible item. Shift is tolerated like
/// in the C++ (only Alt and Super disqualify).
fn ctrl_number_index(combo: KeyCombo) -> Option<usize> {
    let m = combo.modifiers;
    if !m.contains(Modifiers::CTRL) || m.contains(Modifiers::ALT) || m.contains(Modifiers::SUPER) {
        return None;
    }
    match combo.key {
        Key::Digit(0) => Some(9),
        Key::Digit(n @ 1..=9) => Some(usize::from(n) - 1),
        _ => None,
    }
}

fn prev_boundary(s: &str, cursor: usize) -> usize {
    s[..cursor].char_indices().next_back().map_or(0, |(i, _)| i)
}

fn next_boundary(s: &str, cursor: usize) -> usize {
    cursor + s[cursor..].chars().next().map_or(0, char::len_utf8)
}

fn handle_text(state: &mut State, text: &str) -> Vec<Event> {
    if state.has_errors() {
        clear_errors(state);
        return vec![Event::InputChanged];
    }
    state.history_navigation = None;
    let mut changed = false;
    for c in text.chars().filter(|c| !c.is_control()) {
        state.input.insert(state.cursor, c);
        state.cursor += c.len_utf8();
        changed = true;
    }
    if changed {
        vec![Event::InputChanged]
    } else {
        vec![]
    }
}

fn set_input_from_history(state: &mut State, text: String) {
    state.input = text;
    state.cursor = state.input.len();
}

fn handle_key(state: &mut State, combo: KeyCombo, config: &Config) -> Vec<Event> {
    if state.has_errors() {
        clear_errors(state);
        return vec![Event::InputChanged];
    }

    if combo == config.quit_hotkey {
        return vec![Event::ExitRequested];
    }

    if let Some(visible_index) = ctrl_number_index(combo) {
        let absolute = state.visible_offset + visible_index;
        if absolute < state.items.len() {
            state.selected = absolute;
            return vec![
                Event::SelectionChanged,
                Event::ActionRequested(state.items[absolute].command.clone()),
            ];
        }
    }

    let in_file_search = matches!(state.mode, AppMode::FileSearch { .. });
    let in_context_menu = matches!(
        state.mode,
        AppMode::ContextMenu { .. } | AppMode::SourceMenu { .. }
    );
    if in_file_search {
        // Context menu hotkeys work on the selected file directly
        if let Some(path) = state.selected_item().and_then(|i| i.path.as_deref()) {
            for action in make_file_actions(path, config) {
                if action.hotkey == Some(combo) {
                    return vec![Event::ActionRequested(action.command)];
                }
            }
        }
    } else if let Some(item) = state.items.iter().find(|i| i.hotkey == Some(combo)) {
        return vec![Event::ActionRequested(item.command.clone())];
    }

    match combo.key {
        Key::Escape => {
            return vec![if state.background_mode_active {
                Event::VisibilityToggleRequested
            } else {
                Event::ExitRequested
            }];
        }
        Key::Up => {
            if !state.items.is_empty() && state.selected > 0 {
                state.selected -= 1;
                return vec![Event::SelectionChanged];
            }
            if in_file_search && !state.history.is_empty() {
                let nav = state
                    .history_navigation
                    .get_or_insert_with(|| HistoryNavigation {
                        index: state.history.len(),
                        saved_input: state.input.clone(),
                    });
                if nav.index > 0 {
                    nav.index -= 1;
                    let text = state.history[nav.index].clone();
                    set_input_from_history(state, text);
                    return vec![Event::InputChanged];
                }
            }
        }
        Key::Down => {
            if let Some(nav) = &mut state.history_navigation {
                nav.index += 1;
                let text = if nav.index >= state.history.len() {
                    let saved = nav.saved_input.clone();
                    state.history_navigation = None;
                    saved
                } else {
                    state.history[nav.index].clone()
                };
                set_input_from_history(state, text);
                return vec![Event::InputChanged];
            }
            if !state.items.is_empty() {
                if state.selected < state.items.len() - 1 {
                    state.selected += 1;
                } else {
                    state.selected = 0;
                }
                return vec![Event::SelectionChanged];
            }
        }
        Key::Tab => {
            if !in_context_menu && try_open_context_menu(state, config) {
                return vec![Event::ContextMenuToggled];
            }
        }
        Key::Left => {
            if in_context_menu {
                state.mode = AppMode::FileSearch {
                    query: state.input.clone(),
                };
                return vec![Event::ContextMenuToggled];
            }
            if state.cursor > 0 {
                state.cursor = prev_boundary(&state.input, state.cursor);
                return vec![Event::CursorPositionChanged];
            }
        }
        Key::Right if !in_context_menu => {
            if state.cursor < state.input.len() {
                state.cursor = next_boundary(&state.input, state.cursor);
                return vec![Event::CursorPositionChanged];
            }
            if try_open_context_menu(state, config) {
                return vec![Event::ContextMenuToggled];
            }
        }
        Key::Home if !in_context_menu => {
            state.cursor = 0;
            return vec![Event::CursorPositionChanged];
        }
        Key::End if !in_context_menu => {
            state.cursor = state.input.len();
            return vec![Event::CursorPositionChanged];
        }
        Key::Enter => {
            if let Some(item) = state.selected_item() {
                return vec![Event::ActionRequested(item.command.clone())];
            }
        }
        Key::Backspace => {
            state.history_navigation = None;
            if state.cursor > 0 {
                let prev = prev_boundary(&state.input, state.cursor);
                state.input.replace_range(prev..state.cursor, "");
                state.cursor = prev;
                return vec![Event::InputChanged];
            }
        }
        Key::Delete if state.cursor < state.input.len() => {
            let next = next_boundary(&state.input, state.cursor);
            state.input.replace_range(state.cursor..next, "");
            return vec![Event::InputChanged];
        }
        _ => {}
    }
    vec![]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::MouseButton;
    use khala_core::actions::Item;

    fn plain(key: Key) -> Input {
        Input::Key(KeyCombo::new(key, Modifiers::NONE))
    }

    fn with_items(n: usize) -> State {
        let mut s = State::new(vec![], false);
        for i in 0..n {
            let path = std::path::PathBuf::from(format!("/nonexistent/khala-test/{i}"));
            s.items.push(Item {
                title: i.to_string(),
                description: String::new(),
                path: Some(path.clone()),
                command: Command::OpenFile(path),
                hotkey: None,
            });
        }
        s
    }

    #[test]
    fn cursor_moves_by_chars() {
        let config = Config::default();
        let mut s = State::new(vec![], false);
        handle_input(&mut s, &Input::Text("a\u{e4}\u{1f4c4}b".into()), &config);
        assert_eq!(s.input, "a\u{e4}\u{1f4c4}b");
        assert_eq!(s.cursor, s.input.len());
        handle_input(&mut s, &plain(Key::Left), &config);
        handle_input(&mut s, &plain(Key::Left), &config);
        assert_eq!(s.cursor, 3); // before the emoji
        handle_input(&mut s, &plain(Key::Backspace), &config);
        assert_eq!(s.input, "a\u{1f4c4}b");
        handle_input(&mut s, &plain(Key::Delete), &config);
        assert_eq!(s.input, "ab");
        assert_eq!(s.cursor, 1);
        handle_input(&mut s, &plain(Key::Right), &config);
        assert_eq!(s.cursor, 2);
    }

    #[test]
    fn text_rejects_control_characters() {
        let config = Config::default();
        let mut s = State::new(vec![], false);
        let events = handle_input(&mut s, &Input::Text("\n\t\u{7f}".into()), &config);
        assert!(events.is_empty());
        assert_eq!(s.input, "");
        let events = handle_input(&mut s, &Input::Text("a\nb".into()), &config);
        assert_eq!(events, [Event::InputChanged]);
        assert_eq!(s.input, "ab");
    }

    #[test]
    fn hover_and_click() {
        let config = Config::default();
        let mut s = with_items(5);
        assert_eq!(
            handle_input(&mut s, &Input::HoverItem(3), &config),
            [Event::SelectionChanged]
        );
        assert!(handle_input(&mut s, &Input::HoverItem(3), &config).is_empty());
        assert!(handle_input(&mut s, &Input::HoverItem(9), &config).is_empty());
        let events = handle_input(
            &mut s,
            &Input::ClickItem {
                index: 1,
                button: MouseButton::Primary,
            },
            &config,
        );
        assert_eq!(
            events,
            [
                Event::SelectionChanged,
                Event::ActionRequested(s.items[1].command.clone())
            ]
        );
        let events = handle_input(
            &mut s,
            &Input::ClickItem {
                index: 1,
                button: MouseButton::Secondary,
            },
            &config,
        );
        assert_eq!(events, [Event::ContextMenuToggled]);
        assert!(matches!(s.mode, AppMode::ContextMenu { .. }));
    }

    #[test]
    fn viewport_input() {
        let config = Config::default();
        let mut s = State::new(vec![], false);
        let viewport = Input::Viewport {
            max_visible_items: 4,
        };
        assert_eq!(
            handle_input(&mut s, &viewport, &config),
            [Event::ViewportChanged]
        );
        assert_eq!(s.max_visible_items, 4);
        assert!(handle_input(&mut s, &viewport, &config).is_empty());
    }

    #[test]
    fn errors_swallow_text_too() {
        let config = Config::default();
        let mut s = State::new(vec![], false);
        s.push_error("boom");
        let events = handle_input(&mut s, &Input::Text("a".into()), &config);
        assert_eq!(events, [Event::InputChanged]);
        assert_eq!(s.input, "");
        assert!(!s.has_errors());
    }
}
