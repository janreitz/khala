//! Keys, modifiers and key combinations (hotkeys).
//!
//! Ports `ui::KeyCode`, `ui::KeyModifier` and `ui::KeyboardEvent` from
//! `src/types.h`, plus `parse_hotkey` (`src/config.cpp`) and `to_string`
//! (`src/utility.cpp`). The text format is the config file's, e.g.
//! `Alt+Space`, `Ctrl+Shift+K`; it must round-trip exactly like the C++:
//! modifiers always printed in the order Ctrl, Alt, Shift, Super, key names
//! as in `to_string`. Parsing accepts whatever the C++ `parse_hotkey`
//! accepts (check it for case-insensitivity and aliases).
//!
//! Frontends translate their native key events into [`KeyCombo`]s; printable
//! text arrives separately (see `khala_app::Input::Text`).

use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Escape,
    Enter,
    Backspace,
    Delete,
    Tab,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    /// `a`–`z`, stored lowercase
    Letter(char),
    /// `0`–`9`
    Digit(u8),
    /// F1–F12
    F(u8),
}

/// Modifier set. Combine with `|`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const NONE: Self = Self(0);
    pub const CTRL: Self = Self(1 << 0);
    pub const ALT: Self = Self(1 << 1);
    pub const SHIFT: Self = Self(1 << 2);
    /// Win key on Windows, Meta/Super on Linux
    pub const SUPER: Self = Self(1 << 3);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for Modifiers {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub key: Key,
    pub modifiers: Modifiers,
}

impl KeyCombo {
    pub const fn new(key: Key, modifiers: Modifiers) -> Self {
        Self { key, modifiers }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseKeyComboError(pub String);

impl fmt::Display for ParseKeyComboError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid hotkey: {}", self.0)
    }
}

impl std::error::Error for ParseKeyComboError {}

impl FromStr for KeyCombo {
    type Err = ParseKeyComboError;

    /// Case-insensitive, parts separated by `+` (spaces around parts are
    /// trimmed, a trailing `+` is ignored, the last key name wins), exactly
    /// like the C++ `parse_hotkey`.
    ///
    /// Names: `ctrl`/`control`, `alt`, `shift`, `super`/`win`/`meta`,
    /// `space`, `return`/`enter`, `tab`, `escape`/`esc`, `a`-`z`, `0`-`9`,
    /// `f1`-`f12`. Additions over the C++: `backspace`, `delete`/`del`, `up`,
    /// `down`, `left`, `right`, `home`, `end` (the C++ can print these keys
    /// but not parse them back).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseKeyComboError(s.to_owned());
        let mut key = None;
        let mut modifiers = Modifiers::NONE;
        let mut remaining = s;
        while !remaining.is_empty() {
            let part = match remaining.split_once('+') {
                Some((part, rest)) => {
                    remaining = rest;
                    part
                }
                None => std::mem::take(&mut remaining),
            };
            let lower = part.trim_matches(' ').to_ascii_lowercase();
            match lower.as_str() {
                "ctrl" | "control" => modifiers |= Modifiers::CTRL,
                "alt" => modifiers |= Modifiers::ALT,
                "shift" => modifiers |= Modifiers::SHIFT,
                "super" | "win" | "meta" => modifiers |= Modifiers::SUPER,
                "space" => key = Some(Key::Space),
                "return" | "enter" => key = Some(Key::Enter),
                "tab" => key = Some(Key::Tab),
                "escape" | "esc" => key = Some(Key::Escape),
                "backspace" => key = Some(Key::Backspace),
                "delete" | "del" => key = Some(Key::Delete),
                "up" => key = Some(Key::Up),
                "down" => key = Some(Key::Down),
                "left" => key = Some(Key::Left),
                "right" => key = Some(Key::Right),
                "home" => key = Some(Key::Home),
                "end" => key = Some(Key::End),
                other => {
                    key = Some(match other.as_bytes() {
                        [c @ b'a'..=b'z'] => Key::Letter(*c as char),
                        [c @ b'0'..=b'9'] => Key::Digit(c - b'0'),
                        [b'f', c @ b'1'..=b'9'] => Key::F(c - b'0'),
                        [b'f', b'1', c @ b'0'..=b'2'] => Key::F(10 + (c - b'0')),
                        _ => return Err(err()),
                    });
                }
            }
        }
        key.map(|key| KeyCombo { key, modifiers }).ok_or_else(err)
    }
}

impl fmt::Display for KeyCombo {
    /// Modifiers in the order Ctrl, Alt, Shift, Super, then the key name
    /// (`Return`, `BackSpace`, uppercase letters, `F1`...).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (m, name) in [
            (Modifiers::CTRL, "Ctrl+"),
            (Modifiers::ALT, "Alt+"),
            (Modifiers::SHIFT, "Shift+"),
            (Modifiers::SUPER, "Super+"),
        ] {
            if self.modifiers.contains(m) {
                f.write_str(name)?;
            }
        }
        match self.key {
            Key::Escape => f.write_str("Escape"),
            Key::Enter => f.write_str("Return"),
            Key::Backspace => f.write_str("BackSpace"),
            Key::Delete => f.write_str("Delete"),
            Key::Tab => f.write_str("Tab"),
            Key::Space => f.write_str("Space"),
            Key::Up => f.write_str("Up"),
            Key::Down => f.write_str("Down"),
            Key::Left => f.write_str("Left"),
            Key::Right => f.write_str("Right"),
            Key::Home => f.write_str("Home"),
            Key::End => f.write_str("End"),
            Key::Letter(c) => write!(f, "{}", c.to_ascii_uppercase()),
            Key::Digit(d) => write!(f, "{d}"),
            Key::F(n) => write!(f, "F{n}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_keys() -> Vec<Key> {
        let mut keys = vec![
            Key::Escape,
            Key::Enter,
            Key::Backspace,
            Key::Delete,
            Key::Tab,
            Key::Space,
            Key::Up,
            Key::Down,
            Key::Left,
            Key::Right,
            Key::Home,
            Key::End,
        ];
        keys.extend(('a'..='z').map(Key::Letter));
        keys.extend((0..=9).map(Key::Digit));
        keys.extend((1..=12).map(Key::F));
        keys
    }

    #[test]
    fn round_trip_all() {
        let mods = [
            Modifiers::CTRL,
            Modifiers::ALT,
            Modifiers::SHIFT,
            Modifiers::SUPER,
        ];
        for key in all_keys() {
            for bits in 0..16u8 {
                let mut modifiers = Modifiers::NONE;
                for (i, m) in mods.into_iter().enumerate() {
                    if bits & (1 << i) != 0 {
                        modifiers |= m;
                    }
                }
                let combo = KeyCombo::new(key, modifiers);
                let text = combo.to_string();
                assert_eq!(text.parse::<KeyCombo>().unwrap(), combo, "{text}");
            }
        }
    }

    #[test]
    fn formatting_matches_cpp() {
        let all = Modifiers::CTRL | Modifiers::ALT | Modifiers::SHIFT | Modifiers::SUPER;
        assert_eq!(
            KeyCombo::new(Key::Letter('k'), all).to_string(),
            "Ctrl+Alt+Shift+Super+K"
        );
        assert_eq!(
            KeyCombo::new(Key::Space, Modifiers::ALT).to_string(),
            "Alt+Space"
        );
        assert_eq!(
            KeyCombo::new(Key::Enter, Modifiers::NONE).to_string(),
            "Return"
        );
        assert_eq!(
            KeyCombo::new(Key::Backspace, Modifiers::NONE).to_string(),
            "BackSpace"
        );
        assert_eq!(
            KeyCombo::new(Key::F(12), Modifiers::NONE).to_string(),
            "F12"
        );
        assert_eq!(
            KeyCombo::new(Key::Digit(3), Modifiers::CTRL).to_string(),
            "Ctrl+3"
        );
    }

    fn p(s: &str) -> Option<KeyCombo> {
        s.parse().ok()
    }

    #[test]
    fn aliases_and_case() {
        let ctrl_a = KeyCombo::new(Key::Letter('a'), Modifiers::CTRL);
        assert_eq!(p("control+a"), Some(ctrl_a));
        assert_eq!(p("CTRL+A"), Some(ctrl_a));
        assert_eq!(p(" Ctrl + a "), Some(ctrl_a));
        let sup = KeyCombo::new(Key::Tab, Modifiers::SUPER);
        for m in ["super", "win", "meta", "WIN"] {
            assert_eq!(p(&format!("{m}+tab")), Some(sup));
        }
        assert_eq!(p("enter"), Some(KeyCombo::new(Key::Enter, Modifiers::NONE)));
        assert_eq!(p("Return"), p("ENTER"));
        assert_eq!(p("esc"), Some(KeyCombo::new(Key::Escape, Modifiers::NONE)));
        assert_eq!(p("escape"), p("Esc"));
        assert_eq!(p("f9"), Some(KeyCombo::new(Key::F(9), Modifiers::NONE)));
        assert_eq!(p("F10"), Some(KeyCombo::new(Key::F(10), Modifiers::NONE)));
        assert_eq!(p("f12"), Some(KeyCombo::new(Key::F(12), Modifiers::NONE)));
        // C++ quirks: trailing '+' ignored, last key wins
        assert_eq!(p("Ctrl+a+"), Some(ctrl_a));
        assert_eq!(p("b+a+Ctrl"), Some(ctrl_a));
    }

    #[test]
    fn additions() {
        assert_eq!(p("del"), Some(KeyCombo::new(Key::Delete, Modifiers::NONE)));
        assert_eq!(
            p("Alt+Left"),
            Some(KeyCombo::new(Key::Left, Modifiers::ALT))
        );
        assert_eq!(
            p("BackSpace"),
            Some(KeyCombo::new(Key::Backspace, Modifiers::NONE))
        );
    }

    #[test]
    fn invalid() {
        for s in [
            "",
            "Ctrl",
            "Ctrl+",
            "Ctrl+Nope",
            "f0",
            "f13",
            "ab",
            "Ctrl++a",
            "+",
        ] {
            assert_eq!(p(s), None, "{s:?}");
        }
    }
}
