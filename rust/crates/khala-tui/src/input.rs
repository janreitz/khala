//! crossterm events to `khala_app::Input`.

use crate::view::Layout;
use khala_app::{Input, MouseButton, ScrollDirection, State};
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

/// Mouse events become hover, click and scroll inputs. Rows are hit-tested
/// against `layout` and the state's visible offset.
///
/// The wheel scrolls the way the list looks: in the default layout item 0 is
/// at the bottom, so wheel-up (towards the top of the screen) reveals later
/// items, which is the model's `Down`.
pub fn translate_mouse(event: MouseEvent, layout: &Layout, state: &State) -> Option<Input> {
    let hit = layout
        .row_at(event.row)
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
        MouseEventKind::ScrollUp => Some(Input::Scroll(if layout.reverse {
            ScrollDirection::Up
        } else {
            ScrollDirection::Down
        })),
        MouseEventKind::ScrollDown => Some(Input::Scroll(if layout.reverse {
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
        // height 10: prompt y=9, status y=8, item k at y=7-k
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
        // prompt and status rows are not items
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
        // reverse: prompt y=0, status y=1, item k at y=2+k
        assert_eq!(
            translate_mouse(mouse(MouseEventKind::Down(CtButton::Left), 3), &rev, &s),
            Some(Input::ClickItem {
                index: 1,
                button: MouseButton::Primary
            })
        );
    }
}
