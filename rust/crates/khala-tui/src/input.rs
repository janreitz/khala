//! crossterm events to `khala_app::Input`.

use crate::view::Layout;
use khala_app::{AppMode, Input, MouseButton, ScrollDirection, State};
use khala_core::keys::{Key, KeyCombo, Modifiers};
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton as CtButton, MouseEvent,
    MouseEventKind,
};

fn translate_modifiers(m: KeyModifiers) -> Modifiers {
    let mut out = Modifiers::NONE;
    for (ct, ours) in [
        (KeyModifiers::CONTROL, Modifiers::CTRL),
        (KeyModifiers::ALT, Modifiers::ALT),
        (KeyModifiers::SHIFT, Modifiers::SHIFT),
        (KeyModifiers::SUPER, Modifiers::SUPER),
        (KeyModifiers::META, Modifiers::SUPER),
    ] {
        if m.contains(ct) {
            out |= ours;
        }
    }
    out
}

/// Ctrl+C always quits, whatever the app model binds
pub fn is_interrupt(event: &KeyEvent) -> bool {
    event.kind != KeyEventKind::Release
        && event.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(event.code, KeyCode::Char('c' | 'C'))
}

/// How a key scrolls the preview
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewScroll {
    /// Lines, negative towards the start
    Lines(isize),
    /// Pages (the pane's height), negative towards the start
    Pages(isize),
}

/// Shift+Up/Down scroll the preview a line, PgUp/PgDn a page. Up is always
/// towards the start of the file, whatever the layout.
pub fn preview_scroll(event: &KeyEvent) -> Option<PreviewScroll> {
    if event.kind == KeyEventKind::Release {
        return None;
    }
    let shift = event.modifiers == KeyModifiers::SHIFT;
    let plain = event.modifiers == KeyModifiers::NONE;
    match event.code {
        KeyCode::Up if shift => Some(PreviewScroll::Lines(-1)),
        KeyCode::Down if shift => Some(PreviewScroll::Lines(1)),
        KeyCode::PageUp if plain => Some(PreviewScroll::Pages(-1)),
        KeyCode::PageDown if plain => Some(PreviewScroll::Pages(1)),
        _ => None,
    }
}

/// Plain characters become text; named keys and anything with Ctrl, Alt or
/// Super become key combos. Key releases (Windows reports them) and keys the
/// app doesn't know yield `None`.
pub fn translate_key(event: KeyEvent) -> Option<Input> {
    if event.kind == KeyEventKind::Release {
        return None;
    }
    let mut modifiers = translate_modifiers(event.modifiers);
    let key = match event.code {
        KeyCode::Char(c) => {
            if !modifiers.contains(Modifiers::CTRL)
                && !modifiers.contains(Modifiers::ALT)
                && !modifiers.contains(Modifiers::SUPER)
            {
                return Some(Input::Text(c.to_string()));
            }
            // AltGr is reported as Ctrl+Alt on Windows: that's typing
            if modifiers.contains(Modifiers::CTRL)
                && modifiers.contains(Modifiers::ALT)
                && !c.is_ascii_alphanumeric()
                && c != ' '
            {
                return Some(Input::Text(c.to_string()));
            }
            if c.is_ascii_uppercase() {
                modifiers |= Modifiers::SHIFT;
            }
            match c.to_ascii_lowercase() {
                l @ 'a'..='z' => Key::Letter(l),
                d @ '0'..='9' => Key::Digit(d as u8 - b'0'),
                ' ' => Key::Space,
                _ => return None,
            }
        }
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Escape,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => {
            modifiers |= Modifiers::SHIFT;
            Key::Tab
        }
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::F(n @ 1..=12) => Key::F(n),
        _ => return None,
    };
    Some(Input::Key(KeyCombo::new(key, modifiers)))
}

/// What to do with a key, see [`list_key`]
#[derive(Debug, Clone, PartialEq)]
pub enum ListKey {
    /// Hand it to the app
    Pass(Input),
    /// At an end of the list: drop it
    Ignore,
    /// Away from the best match, at the end of the results loaded so far
    /// while the ranker has more: replay it once more results arrive
    Defer(Input),
}

/// Up and Down move the way the list looks, and only within it.
///
/// The app model assumes the GUI's order (best match on top, Up goes towards
/// it). In the default layout the best match is at the bottom next to the
/// prompt, so the keys swap, as the mouse wheel does in [`translate_mouse`].
///
/// The model would step past the best match into the query history, and wrap
/// from the last result back to the first, both of which lose your place in
/// the list, so the keys stop at the ends instead. The model only holds the
/// results loaded so far (a page of look-ahead): a move past those, while
/// there are more matches, is deferred rather than dropped.
pub fn list_key(input: Input, prompt_top: bool, state: &State) -> ListKey {
    classify(orient_key(input, prompt_top), state)
}

/// [`list_key`] for an input already in the model's orientation
pub fn classify(input: Input, state: &State) -> ListKey {
    let Input::Key(KeyCombo { key, .. }) = input else {
        return ListKey::Pass(input);
    };
    let len = state.items.len();
    match key {
        Key::Up if len == 0 || state.selected == 0 => ListKey::Ignore,
        Key::Down if state.selected + 1 >= len => {
            if more_matches_coming(state) {
                ListKey::Defer(input)
            } else {
                ListKey::Ignore
            }
        }
        _ => ListKey::Pass(input),
    }
}

/// Whether the ranker has matches beyond the loaded results
fn more_matches_coming(state: &State) -> bool {
    matches!(state.mode, AppMode::FileSearch { .. })
        && state
            .last_file_update
            .as_ref()
            .is_some_and(|u| u.total_matches > state.items.len())
}

fn orient_key(input: Input, prompt_top: bool) -> Input {
    match input {
        Input::Key(KeyCombo { key, modifiers }) if !prompt_top => {
            let key = match key {
                Key::Up => Key::Down,
                Key::Down => Key::Up,
                other => other,
            };
            Input::Key(KeyCombo::new(key, modifiers))
        }
        other => other,
    }
}

/// Mouse events become hover, click and scroll inputs. Rows are hit-tested
/// against `layout` and the state's visible offset.
///
/// The wheel scrolls the way the list looks: in the default layout item 0 is
/// at the bottom, so wheel-up (towards the top of the screen) reveals later
/// items, which is the model's `Down`.
pub fn translate_mouse(event: MouseEvent, layout: &Layout, state: &State) -> Option<Input> {
    let hit = layout
        .in_list_column(event.column)
        .then(|| layout.row_at(event.row))
        .flatten()
        .map(|k| state.visible_offset + k)
        .filter(|&i| i < state.items.len());
    match event.kind {
        MouseEventKind::Moved => {
            let i = hit?;
            (i != state.selected).then_some(Input::HoverItem(i))
        }
        MouseEventKind::Down(button) => {
            let index = hit?;
            let button = match button {
                CtButton::Left => MouseButton::Primary,
                CtButton::Right => MouseButton::Secondary,
                CtButton::Middle => return None,
            };
            Some(Input::ClickItem { index, button })
        }
        MouseEventKind::ScrollUp => Some(Input::Scroll(if layout.prompt_top {
            ScrollDirection::Up
        } else {
            ScrollDirection::Down
        })),
        MouseEventKind::ScrollDown => Some(Input::Scroll(if layout.prompt_top {
            ScrollDirection::Down
        } else {
            ScrollDirection::Up
        })),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khala_core::actions::{Command, Item};
    use ratatui::crossterm::event::KeyEventState;
    use ratatui::layout::Rect;

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    fn combo(k: Key, m: Modifiers) -> Option<Input> {
        Some(Input::Key(KeyCombo::new(k, m)))
    }

    #[test]
    fn preview_scroll_keys() {
        let shift = KeyModifiers::SHIFT;
        let none = KeyModifiers::NONE;
        let scroll = |code, mods| preview_scroll(&key(code, mods));
        assert_eq!(scroll(KeyCode::Up, shift), Some(PreviewScroll::Lines(-1)));
        assert_eq!(scroll(KeyCode::Down, shift), Some(PreviewScroll::Lines(1)));
        assert_eq!(
            scroll(KeyCode::PageUp, none),
            Some(PreviewScroll::Pages(-1))
        );
        assert_eq!(
            scroll(KeyCode::PageDown, none),
            Some(PreviewScroll::Pages(1))
        );
        // Plain arrows move in the list; other modifiers aren't ours
        assert_eq!(scroll(KeyCode::Up, none), None);
        assert_eq!(scroll(KeyCode::Down, KeyModifiers::CONTROL), None);
        assert_eq!(scroll(KeyCode::PageUp, shift), None);
        let mut release = key(KeyCode::PageDown, none);
        release.kind = KeyEventKind::Release;
        assert_eq!(preview_scroll(&release), None);
    }

    #[test]
    fn arrows_stop_at_the_ends_of_the_list() {
        let up = Input::Key(KeyCombo::new(Key::Up, Modifiers::NONE));
        let down = Input::Key(KeyCombo::new(Key::Down, Modifiers::NONE));
        let mut s = state(0, 0, 0);
        s.history = vec!["old query".into()];
        // Empty list: no history, nothing
        assert_eq!(list_key(up.clone(), true, &s), ListKey::Ignore);
        assert_eq!(list_key(down.clone(), true, &s), ListKey::Ignore);

        s.items = state(3, 0, 0).items;
        // Best match selected: towards it is the edge, away from it is fine.
        // Reverse layout: best match on top, so Up is the edge.
        assert_eq!(list_key(up.clone(), true, &s), ListKey::Ignore);
        assert_eq!(
            list_key(down.clone(), true, &s),
            ListKey::Pass(down.clone())
        );
        // Default layout: best match at the bottom, so Down is the edge
        assert_eq!(list_key(down.clone(), false, &s), ListKey::Ignore);
        assert_eq!(list_key(up.clone(), false, &s), ListKey::Pass(down.clone()));

        // Last item selected: no wrap-around
        s.selected = 2;
        assert_eq!(list_key(down.clone(), true, &s), ListKey::Ignore);
        assert_eq!(list_key(up.clone(), false, &s), ListKey::Ignore);
        assert_eq!(list_key(up.clone(), true, &s), ListKey::Pass(up.clone()));

        let text = Input::Text("k".into());
        assert_eq!(list_key(text.clone(), false, &s), ListKey::Pass(text));
    }

    #[test]
    fn moves_past_the_loaded_results_wait_for_more() {
        let down = Input::Key(KeyCombo::new(Key::Down, Modifiers::NONE));
        let mut s = state(3, 0, 2);
        s.last_file_update = Some(khala_core::ranker::ResultUpdate {
            total_matches: 10,
            ..Default::default()
        });
        assert_eq!(classify(down.clone(), &s), ListKey::Defer(down.clone()));
        // All loaded: the real end
        s.last_file_update.as_mut().unwrap().total_matches = 3;
        assert_eq!(classify(down.clone(), &s), ListKey::Ignore);
        // Outside file search there's nothing more to load
        s.last_file_update.as_mut().unwrap().total_matches = 10;
        s.mode = AppMode::CommandSearch {
            query: String::new(),
        };
        assert_eq!(classify(down, &s), ListKey::Ignore);
    }

    #[test]
    fn arrows_follow_the_layout() {
        let up = Input::Key(KeyCombo::new(Key::Up, Modifiers::NONE));
        let down = Input::Key(KeyCombo::new(Key::Down, Modifiers::SHIFT));
        let shifted_up = Input::Key(KeyCombo::new(Key::Up, Modifiers::SHIFT));
        let plain_down = Input::Key(KeyCombo::new(Key::Down, Modifiers::NONE));
        assert_eq!(orient_key(up.clone(), false), plain_down);
        assert_eq!(orient_key(down.clone(), false), shifted_up);
        assert_eq!(orient_key(up.clone(), true), up);
        let text = Input::Text("k".into());
        assert_eq!(orient_key(text.clone(), false), text);
    }

    #[test]
    fn plain_chars_are_text() {
        assert_eq!(
            translate_key(key(KeyCode::Char('a'), KeyModifiers::NONE)),
            Some(Input::Text("a".into()))
        );
        assert_eq!(
            translate_key(key(KeyCode::Char('A'), KeyModifiers::SHIFT)),
            Some(Input::Text("A".into()))
        );
        assert_eq!(
            translate_key(key(KeyCode::Char(' '), KeyModifiers::NONE)),
            Some(Input::Text(" ".into()))
        );
    }

    #[test]
    fn ctrl_and_alt_make_combos() {
        assert_eq!(
            translate_key(key(KeyCode::Char('o'), KeyModifiers::CONTROL)),
            combo(Key::Letter('o'), Modifiers::CTRL)
        );
        assert_eq!(
            translate_key(key(KeyCode::Char('3'), KeyModifiers::CONTROL)),
            combo(Key::Digit(3), Modifiers::CTRL)
        );
        assert_eq!(
            translate_key(key(KeyCode::Char(' '), KeyModifiers::ALT)),
            combo(Key::Space, Modifiers::ALT)
        );
        assert_eq!(
            translate_key(key(
                KeyCode::Char('K'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            )),
            combo(Key::Letter('k'), Modifiers::CTRL | Modifiers::SHIFT)
        );
        assert_eq!(
            translate_key(key(KeyCode::Char('['), KeyModifiers::CONTROL)),
            None
        );
    }

    #[test]
    fn altgr_is_text() {
        assert_eq!(
            translate_key(key(
                KeyCode::Char('€'),
                KeyModifiers::CONTROL | KeyModifiers::ALT
            )),
            Some(Input::Text("€".into()))
        );
    }

    #[test]
    fn named_keys() {
        let n = KeyModifiers::NONE;
        assert_eq!(
            translate_key(key(KeyCode::Enter, n)),
            combo(Key::Enter, Modifiers::NONE)
        );
        assert_eq!(
            translate_key(key(KeyCode::Esc, n)),
            combo(Key::Escape, Modifiers::NONE)
        );
        assert_eq!(
            translate_key(key(KeyCode::BackTab, KeyModifiers::SHIFT)),
            combo(Key::Tab, Modifiers::SHIFT)
        );
        assert_eq!(
            translate_key(key(KeyCode::F(5), n)),
            combo(Key::F(5), Modifiers::NONE)
        );
        assert_eq!(translate_key(key(KeyCode::F(20), n)), None);
        assert_eq!(translate_key(key(KeyCode::PageUp, n)), None);
    }

    #[test]
    fn releases_are_ignored_and_ctrl_c_is_interrupt() {
        let release = KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Release,
            state: KeyEventState::NONE,
        };
        assert_eq!(translate_key(release), None);
        assert!(is_interrupt(&key(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        )));
        assert!(!is_interrupt(&key(KeyCode::Char('c'), KeyModifiers::NONE)));
        assert!(!is_interrupt(&key(
            KeyCode::Char('x'),
            KeyModifiers::CONTROL
        )));
    }

    fn state(n: usize, offset: usize, selected: usize) -> State {
        let mut s = State::new(vec![], false);
        for _ in 0..n {
            s.items.push(Item {
                title: String::new(),
                description: String::new(),
                path: None,
                command: Command::Noop,
                hotkey: None,
            });
        }
        s.visible_offset = offset;
        s.selected = selected;
        s
    }

    fn mouse(kind: MouseEventKind, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column: 3,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn mouse_hit_testing_default_layout() {
        // height 10: hints y=9, prompt y=8, item k at y=7-k
        let layout = Layout::new(Rect::new(0, 0, 40, 10), false);
        let s = state(20, 5, 5);
        assert_eq!(
            translate_mouse(mouse(MouseEventKind::Moved, 7), &layout, &s),
            None,
            "already selected"
        );
        assert_eq!(
            translate_mouse(mouse(MouseEventKind::Moved, 5), &layout, &s),
            Some(Input::HoverItem(7))
        );
        assert_eq!(
            translate_mouse(mouse(MouseEventKind::Down(CtButton::Left), 6), &layout, &s),
            Some(Input::ClickItem {
                index: 6,
                button: MouseButton::Primary
            })
        );
        assert_eq!(
            translate_mouse(mouse(MouseEventKind::Down(CtButton::Right), 0), &layout, &s),
            Some(Input::ClickItem {
                index: 12,
                button: MouseButton::Secondary
            })
        );
        // prompt and hint rows are not items
        for y in [8, 9] {
            assert_eq!(
                translate_mouse(mouse(MouseEventKind::Down(CtButton::Left), y), &layout, &s),
                None
            );
        }
        assert_eq!(
            translate_mouse(
                mouse(MouseEventKind::Down(CtButton::Middle), 7),
                &layout,
                &s
            ),
            None
        );
    }

    #[test]
    fn clicks_in_the_preview_are_not_on_items() {
        // 80 wide: 31 columns of results
        let layout = Layout::with_preview(Rect::new(0, 0, 80, 10), false, true);
        let s = state(20, 0, 0);
        let click = |column| {
            let mut event = mouse(MouseEventKind::Down(CtButton::Left), 6);
            event.column = column;
            translate_mouse(event, &layout, &s)
        };
        assert_eq!(
            click(30),
            Some(Input::ClickItem {
                index: 1,
                button: MouseButton::Primary
            })
        );
        assert_eq!(click(31), None);
    }

    #[test]
    fn mouse_beyond_items_and_wheel() {
        let layout = Layout::new(Rect::new(0, 0, 40, 10), false);
        let s = state(2, 0, 0);
        assert_eq!(
            translate_mouse(mouse(MouseEventKind::Down(CtButton::Left), 4), &layout, &s),
            None
        );
        assert_eq!(
            translate_mouse(mouse(MouseEventKind::ScrollUp, 4), &layout, &s),
            Some(Input::Scroll(ScrollDirection::Down))
        );
        let rev = Layout::new(Rect::new(0, 0, 40, 10), true);
        assert_eq!(
            translate_mouse(mouse(MouseEventKind::ScrollUp, 4), &rev, &s),
            Some(Input::Scroll(ScrollDirection::Up))
        );
        // prompt on top: prompt y=0, item k at y=1+k, hints y=9
        assert_eq!(
            translate_mouse(mouse(MouseEventKind::Down(CtButton::Left), 2), &rev, &s),
            Some(Input::ClickItem {
                index: 1,
                button: MouseButton::Primary
            })
        );
    }
}
