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

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let _ = s;
        todo!()
    }
}

impl fmt::Display for KeyCombo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let _ = f;
        todo!()
    }
}
