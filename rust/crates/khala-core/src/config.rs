//! Configuration: `config.ini`, themes and custom command files.
//!
//! Ports `src/config.{h,cpp}`. Same file formats, keys, defaults and
//! leniency: parsing never fails as a whole. The C++ is very forgiving and
//! mostly silent: unparsable numbers keep the default, out-of-range values
//! are accepted (`font_size=-3`, `x_position=1.5`), booleans other than
//! `true` are false; it only warns about index roots and ignore dirs that
//! don't exist. Keep that for parity; stricter validation is a separate,
//! later change. `rust/goldens/config/invalid.ini` covers these cases.
//!
//! `Config::save` must produce byte-identical output to the C++ for the same
//! values (golden data in `rust/goldens/config/`). Watch out for:
//! - Number formatting: C++ streams print doubles like `%g` (6 significant
//!   digits, no trailing zeros: `0.5`, `0.03`), which differs from Rust's
//!   `Display` for values like `0.1 + 0.2`.
//! - `index_root`/`ignore_dir` are written canonicalized.
//! - Set ordering: `index_roots`, `ignore_dirs` and `ignore_dir_names` are
//!   `std::set`s, so they're written sorted (hence `BTreeSet` here).
//!
//! Deviation: trailing `\r` is stripped from every line. The C++ keeps it,
//! so a config or theme saved with Windows line endings silently fails
//! (`theme=nord\r` isn't found, `hotkey=Alt+F1\r` falls back to the default).
//! Needs its own unit test, since the goldens follow the C++.
//!
//! The README section "Configuration" documents the formats for users.

use crate::keys::KeyCombo;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// RGBA, each channel 0.0–1.0
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

/// Parses `#RGB`, `#RRGGBB`, `#RRGGBBAA` and whatever else the C++
/// `parse_color` accepts.
pub fn parse_color(s: &str) -> Option<Color> {
    let _ = s;
    todo!()
}

/// Theme colors, loaded from `themes/<name>.ini`
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub input_background: Color,
    pub background: Color,
    pub border: Color,
    pub text: Color,
    pub selection: Color,
    pub selection_text: Color,
    pub description: Color,
    pub selection_description: Color,
}

impl Default for Theme {
    /// The C++ defaults (`default-light`)
    fn default() -> Self {
        todo!()
    }
}

/// Where a custom command shows up
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionType {
    /// Context menu of files
    File,
    /// Context menu of directories
    Directory,
    /// Command search (`>` prefix)
    Utility,
}

/// A custom command from `commands/*.ini`
#[derive(Debug, Clone, PartialEq)]
pub struct CustomActionDef {
    pub title: String,
    pub description: String,
    pub shell_cmd: String,
    pub action_type: ActionType,
    pub stdout_to_clipboard: bool,
    /// Overrides `Config::default_shell`
    pub shell: Option<String>,
    pub hotkey: Option<KeyCombo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    // Window position and size, as fractions of the primary monitor
    pub width_ratio: f64,
    pub height_ratio: f64,
    pub x_position: f64,
    pub y_position: f64,

    pub font_name: String,
    /// Not validated, like the C++ (may be zero or negative)
    pub font_size: i32,
    pub theme_name: String,
    pub theme: Theme,

    pub editor: String,
    pub file_manager: String,
    pub default_shell: String,
    pub quit_on_action: bool,

    /// Start hidden and toggle with `hotkey`. Only honoured where global
    /// hotkeys exist (X11 sessions, Windows); ignored on Wayland.
    pub background_mode: bool,
    pub hotkey: KeyCombo,
    pub quit_hotkey: KeyCombo,

    pub index_roots: BTreeSet<PathBuf>,
    pub ignore_dirs: BTreeSet<PathBuf>,
    pub ignore_dir_names: BTreeSet<String>,

    /// From `commands/*.ini` in the user and system data dirs
    pub custom_actions: Vec<CustomActionDef>,
    /// The file this config was loaded from
    pub config_path: PathBuf,
}

impl Default for Config {
    /// The C++ defaults, per platform (see `src/config.h`)
    fn default() -> Self {
        todo!()
    }
}

impl Config {
    /// `~/.config/khala/config.ini` on Linux, `%APPDATA%\khala\config.ini` on
    /// Windows
    pub fn default_path() -> PathBuf {
        todo!()
    }

    pub fn default_index_roots() -> BTreeSet<PathBuf> {
        todo!()
    }

    /// Writes the config in the C++ format (see module docs)
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let _ = path;
        todo!()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigLoadResult {
    pub config: Config,
    /// Human-readable, shown in the UI's error mode
    pub warnings: Vec<String>,
}

/// Loads `path` (creating it with defaults if missing, like the C++), then
/// the theme and custom commands. Never fails; problems become warnings.
/// Uses [`crate::platform::khala_data_dir`] as the installed data dir.
pub fn load_config(path: &Path) -> ConfigLoadResult {
    load_config_from(path, &crate::platform::khala_data_dir())
}

/// Like [`load_config`] with an explicit installed data dir (the C++
/// `KHALA_INSTALL_DIR`). Themes are looked up in `<data_dir>/themes` then
/// `<config dir>/themes`; custom commands are read from `<data_dir>/commands`
/// and `<config dir>/commands`, in the C++ order.
pub fn load_config_from(path: &Path, data_dir: &Path) -> ConfigLoadResult {
    let _ = (path, data_dir);
    todo!()
}

/// Loads theme `name` from the first of `theme_dirs` that has it.
pub fn load_theme(name: &str, theme_dirs: &[PathBuf]) -> Result<Theme, String> {
    let _ = (name, theme_dirs);
    todo!()
}
