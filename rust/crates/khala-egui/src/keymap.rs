//! Translates egui input events into the app model's [`Input`]s.
//!
//! The app model owns the query text and cursor (there is no egui `TextEdit`),
//! so keys must reach it exactly once: printable text as [`Input::Text`],
//! everything else as [`Input::Key`].

use eframe::egui::{self, Event, MouseWheelUnit, PointerButton};
use khala_app::{Input, MouseButton, ScrollDirection};
use khala_core::keys::{Key, KeyCombo, Modifiers};

/// The khala key for an egui key, if khala has one
pub fn map_key(key: egui::Key) -> Option<Key> {
    use egui::Key as K;
    Some(match key {
        K::Escape => Key::Escape,
        K::Enter => Key::Enter,
        K::Backspace => Key::Backspace,
        K::Delete => Key::Delete,
        K::Tab => Key::Tab,
        K::Space => Key::Space,
        K::ArrowUp => Key::Up,
        K::ArrowDown => Key::Down,
        K::ArrowLeft => Key::Left,
        K::ArrowRight => Key::Right,
        K::Home => Key::Home,
        K::End => Key::End,
        K::Num0 => Key::Digit(0),
        K::Num1 => Key::Digit(1),
        K::Num2 => Key::Digit(2),
        K::Num3 => Key::Digit(3),
        K::Num4 => Key::Digit(4),
        K::Num5 => Key::Digit(5),
        K::Num6 => Key::Digit(6),
        K::Num7 => Key::Digit(7),
        K::Num8 => Key::Digit(8),
        K::Num9 => Key::Digit(9),
        K::F1 => Key::F(1),
        K::F2 => Key::F(2),
        K::F3 => Key::F(3),
        K::F4 => Key::F(4),
        K::F5 => Key::F(5),
        K::F6 => Key::F(6),
        K::F7 => Key::F(7),
        K::F8 => Key::F(8),
        K::F9 => Key::F(9),
        K::F10 => Key::F(10),
        K::F11 => Key::F(11),
        K::F12 => Key::F(12),
        other => return letter(other).map(Key::Letter),
    })
}

fn letter(key: egui::Key) -> Option<char> {
    // egui names its letter keys A..Z; the name is the letter
    let mut chars = key.name().chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c.to_ascii_lowercase()),
        _ => None,
    }
}

pub fn map_modifiers(m: egui::Modifiers) -> Modifiers {
    let mut out = Modifiers::NONE;
    if m.ctrl {
        out |= Modifiers::CTRL;
    }
    if m.alt {
        out |= Modifiers::ALT;
    }
    if m.shift {
        out |= Modifiers::SHIFT;
    }
    if m.mac_cmd {
        out |= Modifiers::SUPER;
    }
    out
}

/// Whether the key types a character (reported separately as text) when no
/// Ctrl/Alt/Super is held
fn types_text(key: Key) -> bool {
    matches!(key, Key::Letter(_) | Key::Digit(_) | Key::Space)
}

fn is_command(m: egui::Modifiers) -> bool {
    m.ctrl || m.alt || m.mac_cmd
}

/// Stateful because wheel events may arrive in fractions of a row, and text
/// events don't carry modifiers.
#[derive(Debug, Default)]
pub struct EventTranslator {
    scroll_accumulator: f32,
    modifiers: egui::Modifiers,
}

impl EventTranslator {
    /// Translates one event. `hit_test` maps a pointer position (window
    /// coordinates) to an absolute item index; `item_height` is the row height
    /// for converting pixel scrolling into rows.
    pub fn translate(
        &mut self,
        event: &Event,
        item_height: f32,
        hit_test: impl Fn(egui::Pos2) -> Option<usize>,
    ) -> Vec<Input> {
        match event {
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => {
                self.modifiers = *modifiers;
                let Some(khala_key) = map_key(*key) else {
                    return vec![];
                };
                if !is_command(*modifiers) && types_text(khala_key) {
                    return vec![];
                }
                vec![Input::Key(KeyCombo::new(
                    khala_key,
                    map_modifiers(*modifiers),
                ))]
            }
            Event::Key {
                pressed: false,
                modifiers,
                ..
            }
            | Event::ModifiersChanged(modifiers) => {
                self.modifiers = *modifiers;
                vec![]
            }
            Event::Text(text) => {
                // Alt+letter is a shortcut; the system may still report text
                if self.modifiers.alt && !self.modifiers.ctrl {
                    vec![]
                } else {
                    vec![Input::Text(text.clone())]
                }
            }
            // winit turns Ctrl+X/C/V into these instead of key events. They
            // may be bound to actions (Ctrl+C copies the path), so pass
            // them on as keys.
            Event::Cut => vec![ctrl_key('x')],
            Event::Copy => vec![ctrl_key('c')],
            Event::Paste(_) => vec![ctrl_key('v')],
            Event::PointerMoved(pos) => hit_test(*pos).map(Input::HoverItem).into_iter().collect(),
            Event::PointerButton {
                pos,
                button,
                pressed: true,
                ..
            } => {
                let button = match button {
                    PointerButton::Primary => MouseButton::Primary,
                    PointerButton::Secondary => MouseButton::Secondary,
                    _ => return vec![],
                };
                hit_test(*pos)
                    .map(|index| Input::ClickItem { index, button })
                    .into_iter()
                    .collect()
            }
            Event::MouseWheel { unit, delta, .. } => self.scroll(*unit, delta.y, item_height),
            _ => vec![],
        }
    }

    fn scroll(&mut self, unit: MouseWheelUnit, dy: f32, item_height: f32) -> Vec<Input> {
        if dy == 0.0 {
            return vec![];
        }
        let steps = match unit {
            // A wheel notch is one row, like the C++ (X11 buttons 4/5)
            MouseWheelUnit::Line => dy.abs().round().max(1.0) as usize,
            MouseWheelUnit::Page => 5,
            MouseWheelUnit::Point => {
                self.scroll_accumulator += dy;
                let rows = (self.scroll_accumulator.abs() / item_height).floor();
                self.scroll_accumulator -= rows * item_height * self.scroll_accumulator.signum();
                rows as usize
            }
        };
        // Positive deltas move the content down, i.e. show earlier rows
        let direction = if dy > 0.0 {
            ScrollDirection::Up
        } else {
            ScrollDirection::Down
        };
        vec![Input::Scroll(direction); steps]
    }
}

fn ctrl_key(letter: char) -> Input {
    Input::Key(KeyCombo::new(Key::Letter(letter), Modifiers::CTRL))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Pos2, Vec2};

    fn key_event(key: egui::Key, modifiers: egui::Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn ctrl() -> egui::Modifiers {
        egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        }
    }

    fn translate(t: &mut EventTranslator, e: &Event) -> Vec<Input> {
        t.translate(e, 32.0, |_| None)
    }

    #[test]
    fn maps_keys() {
        assert_eq!(map_key(egui::Key::A), Some(Key::Letter('a')));
        assert_eq!(map_key(egui::Key::Z), Some(Key::Letter('z')));
        assert_eq!(map_key(egui::Key::Num7), Some(Key::Digit(7)));
        assert_eq!(map_key(egui::Key::F12), Some(Key::F(12)));
        assert_eq!(map_key(egui::Key::ArrowLeft), Some(Key::Left));
        assert_eq!(map_key(egui::Key::Enter), Some(Key::Enter));
        assert_eq!(map_key(egui::Key::Colon), None);
    }

    #[test]
    fn plain_letters_are_text_only() {
        let mut t = EventTranslator::default();
        assert!(translate(&mut t, &key_event(egui::Key::A, Default::default())).is_empty());
        assert_eq!(
            translate(&mut t, &Event::Text("a".into())),
            vec![Input::Text("a".into())]
        );
        // Shift+1 types "!" through text
        let shift = egui::Modifiers {
            shift: true,
            ..Default::default()
        };
        assert!(translate(&mut t, &key_event(egui::Key::Num1, shift)).is_empty());
        assert!(translate(&mut t, &key_event(egui::Key::Space, Default::default())).is_empty());
    }

    #[test]
    fn non_text_keys_are_keys() {
        let mut t = EventTranslator::default();
        for (egui_key, key) in [
            (egui::Key::Tab, Key::Tab),
            (egui::Key::ArrowDown, Key::Down),
            (egui::Key::Escape, Key::Escape),
            (egui::Key::Backspace, Key::Backspace),
        ] {
            assert_eq!(
                translate(&mut t, &key_event(egui_key, Default::default())),
                vec![Input::Key(KeyCombo::new(key, Modifiers::NONE))]
            );
        }
    }

    #[test]
    fn modified_letters_are_keys() {
        let mut t = EventTranslator::default();
        assert_eq!(
            translate(&mut t, &key_event(egui::Key::K, ctrl())),
            vec![Input::Key(KeyCombo::new(Key::Letter('k'), Modifiers::CTRL))]
        );
        let ctrl_shift = egui::Modifiers {
            shift: true,
            ..ctrl()
        };
        assert_eq!(
            translate(&mut t, &key_event(egui::Key::Num3, ctrl_shift)),
            vec![Input::Key(KeyCombo::new(
                Key::Digit(3),
                Modifiers::CTRL | Modifiers::SHIFT
            ))]
        );
        let alt = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            translate(&mut t, &key_event(egui::Key::Space, alt)),
            vec![Input::Key(KeyCombo::new(Key::Space, Modifiers::ALT))]
        );
    }

    #[test]
    fn text_after_alt_key_is_dropped() {
        let mut t = EventTranslator::default();
        let alt = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        translate(&mut t, &key_event(egui::Key::X, alt));
        assert!(translate(&mut t, &Event::Text("x".into())).is_empty());
        // Released again: text flows
        translate(&mut t, &Event::ModifiersChanged(Default::default()));
        assert_eq!(translate(&mut t, &Event::Text("x".into())).len(), 1);
    }

    #[test]
    fn clipboard_events_become_ctrl_keys() {
        let mut t = EventTranslator::default();
        assert_eq!(translate(&mut t, &Event::Copy), vec![ctrl_key('c')]);
        assert_eq!(translate(&mut t, &Event::Cut), vec![ctrl_key('x')]);
        assert_eq!(
            translate(&mut t, &Event::Paste("p".into())),
            vec![ctrl_key('v')]
        );
    }

    #[test]
    fn key_release_is_ignored() {
        let mut t = EventTranslator::default();
        let e = Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Default::default(),
        };
        assert!(translate(&mut t, &e).is_empty());
    }

    #[test]
    fn pointer_events_use_hit_test() {
        let mut t = EventTranslator::default();
        let hit = |p: Pos2| (p.y > 50.0).then_some(3);
        let moved = |y| Event::PointerMoved(Pos2::new(10.0, y));
        assert!(t.translate(&moved(10.0), 32.0, hit).is_empty());
        assert_eq!(
            t.translate(&moved(60.0), 32.0, hit),
            vec![Input::HoverItem(3)]
        );
        let click = |button, pressed| Event::PointerButton {
            pos: Pos2::new(10.0, 60.0),
            button,
            pressed,
            modifiers: Default::default(),
        };
        assert_eq!(
            t.translate(&click(PointerButton::Secondary, true), 32.0, hit),
            vec![Input::ClickItem {
                index: 3,
                button: MouseButton::Secondary
            }]
        );
        assert!(
            t.translate(&click(PointerButton::Primary, false), 32.0, hit)
                .is_empty()
        );
        assert!(
            t.translate(&click(PointerButton::Middle, true), 32.0, hit)
                .is_empty()
        );
    }

    fn wheel(unit: MouseWheelUnit, dy: f32) -> Event {
        Event::MouseWheel {
            unit,
            delta: Vec2::new(0.0, dy),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: Default::default(),
        }
    }

    #[test]
    fn wheel_notches() {
        let mut t = EventTranslator::default();
        assert_eq!(
            translate(&mut t, &wheel(MouseWheelUnit::Line, 1.0)),
            vec![Input::Scroll(ScrollDirection::Up)]
        );
        assert_eq!(
            translate(&mut t, &wheel(MouseWheelUnit::Line, -2.0)),
            vec![Input::Scroll(ScrollDirection::Down); 2]
        );
    }

    #[test]
    fn pixel_scrolling_accumulates() {
        let mut t = EventTranslator::default();
        assert!(translate(&mut t, &wheel(MouseWheelUnit::Point, -20.0)).is_empty());
        assert_eq!(
            translate(&mut t, &wheel(MouseWheelUnit::Point, -20.0)),
            vec![Input::Scroll(ScrollDirection::Down)]
        );
        // 8 pixels remain; the direction can flip
        assert!(translate(&mut t, &wheel(MouseWheelUnit::Point, 10.0)).is_empty());
        assert_eq!(
            translate(&mut t, &wheel(MouseWheelUnit::Point, 70.0)),
            vec![Input::Scroll(ScrollDirection::Up); 2]
        );
    }
}
