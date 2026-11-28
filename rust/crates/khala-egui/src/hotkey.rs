//! The global hotkey (background mode): conversion from khala's key combos
//! and registration. Only X11 and Windows can do this; Wayland has no global
//! shortcuts for clients, so there it's never registered (like the C++).

use global_hotkey::hotkey::{Code, HotKey, Modifiers as HkModifiers};
use khala_core::keys::{Key, KeyCombo, Modifiers};
use std::str::FromStr;

/// The `keyboard_types` code name for a key
fn code_name(key: Key) -> String {
    match key {
        Key::Escape => "Escape".into(),
        Key::Enter => "Enter".into(),
        Key::Backspace => "Backspace".into(),
        Key::Delete => "Delete".into(),
        Key::Tab => "Tab".into(),
        Key::Space => "Space".into(),
        Key::Up => "ArrowUp".into(),
        Key::Down => "ArrowDown".into(),
        Key::Left => "ArrowLeft".into(),
        Key::Right => "ArrowRight".into(),
        Key::Home => "Home".into(),
        Key::End => "End".into(),
        Key::Letter(c) => format!("Key{}", c.to_ascii_uppercase()),
        Key::Digit(d) => format!("Digit{d}"),
        Key::F(n) => format!("F{n}"),
    }
}

pub fn to_hotkey(combo: KeyCombo) -> Option<HotKey> {
    let code = Code::from_str(&code_name(combo.key)).ok()?;
    let mut mods = HkModifiers::empty();
    for (khala, hk) in [
        (Modifiers::CTRL, HkModifiers::CONTROL),
        (Modifiers::ALT, HkModifiers::ALT),
        (Modifiers::SHIFT, HkModifiers::SHIFT),
        (Modifiers::SUPER, HkModifiers::META),
    ] {
        if combo.modifiers.contains(khala) {
            mods |= hk;
        }
    }
    Some(HotKey::new((!mods.is_empty()).then_some(mods), code))
}

/// Whether this session can have global hotkeys at all
pub fn supported() -> bool {
    cfg!(windows) || (cfg!(target_os = "linux") && crate::platform::uses_x11())
}

/// Registers `combo` globally. The manager must be kept alive for the
/// registration to stay active.
pub fn register(combo: KeyCombo) -> Result<global_hotkey::GlobalHotKeyManager, String> {
    if !supported() {
        return Err("global hotkeys are not available in this session".into());
    }
    let hotkey = to_hotkey(combo).ok_or("unsupported hotkey")?;
    let manager = global_hotkey::GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
    manager.register(hotkey).map_err(|e| e.to_string())?;
    Ok(manager)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn combo(s: &str) -> KeyCombo {
        s.parse().unwrap()
    }

    #[test]
    fn converts_common_hotkeys() {
        assert_eq!(
            to_hotkey(combo("Alt+Space")),
            Some(HotKey::new(Some(HkModifiers::ALT), Code::Space))
        );
        assert_eq!(
            to_hotkey(combo("Ctrl+Shift+K")),
            Some(HotKey::new(
                Some(HkModifiers::CONTROL | HkModifiers::SHIFT),
                Code::KeyK
            ))
        );
        assert_eq!(
            to_hotkey(combo("Super+3")),
            Some(HotKey::new(Some(HkModifiers::META), Code::Digit3))
        );
        assert_eq!(to_hotkey(combo("F9")), Some(HotKey::new(None, Code::F9)));
    }

    #[test]
    fn every_key_converts() {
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
        for key in keys {
            assert!(
                to_hotkey(KeyCombo::new(key, Modifiers::CTRL)).is_some(),
                "{key:?}"
            );
        }
    }
}
