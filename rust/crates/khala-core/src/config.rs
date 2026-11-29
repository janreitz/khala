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

use crate::keys::{Key, KeyCombo, Modifiers};
use std::collections::{BTreeMap, BTreeSet};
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
///
/// Like the C++ (`std::from_chars` per component), a component whose second
/// digit is not a hex digit is read from its first digit alone (`#1g1g1g`
/// parses as `#010101`); a non-hex first digit is an error.
pub fn parse_color(s: &str) -> Option<Color> {
    let hex = s.strip_prefix('#')?.as_bytes();
    let expanded: Vec<u8>;
    let hex = if hex.len() == 3 || hex.len() == 4 {
        expanded = hex.iter().flat_map(|&c| [c, c]).collect();
        &expanded[..]
    } else {
        hex
    };
    if hex.len() != 6 && hex.len() != 8 {
        return None;
    }
    let component = |offset: usize| -> Option<f32> {
        let first = (hex[offset] as char).to_digit(16)?;
        let value = match (hex[offset + 1] as char).to_digit(16) {
            Some(second) => first * 16 + second,
            None => first,
        };
        Some((f64::from(value) / 255.0) as f32)
    };
    Some(Color {
        r: component(0)?,
        g: component(2)?,
        b: component(4)?,
        a: if hex.len() == 8 { component(6)? } else { 1.0 },
    })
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
        let c = |s: &str| parse_color(s).expect("valid built-in color");
        Self {
            input_background: c("#EBEBEB"),
            background: c("#FFF"),
            border: c("#E0E0E0"),
            text: c("#000"),
            selection: c("#4D99FF"),
            selection_text: c("#FFF"),
            description: c("#808080"),
            selection_description: c("#D9D9D9"),
        }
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
    /// Rank results that were picked often and recently higher
    /// (`khala_core::frecency`). Rust only, and only written when off
    /// (`frecency=false`), so the saved file stays the
    /// C++'s while it's on.
    pub frecency: bool,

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
    /// From `sources/*.ini` in the user and system data dirs, see
    /// [`crate::sources`]
    pub sources: Vec<crate::sources::SourceDef>,
    /// The file this config was loaded from
    pub config_path: PathBuf,
}

impl Default for Config {
    /// The C++ defaults, per platform (see `src/config.h`)
    fn default() -> Self {
        let theme_name = "default-light".to_owned();
        Self {
            width_ratio: 0.5,
            height_ratio: 0.6,
            x_position: 0.25,
            y_position: 0.20,
            font_name: "monospace".to_owned(),
            font_size: 10,
            theme_name,
            theme: Theme::default(),
            editor: "xdg-open".to_owned(),
            file_manager: "xdg-open".to_owned(),
            default_shell: if cfg!(windows) { "cmd.exe" } else { "sh" }.to_owned(),
            quit_on_action: true,
            frecency: true,
            background_mode: true,
            hotkey: KeyCombo::new(Key::Space, Modifiers::ALT),
            quit_hotkey: KeyCombo::new(Key::Letter('q'), Modifiers::CTRL),
            index_roots: Self::default_index_roots(),
            ignore_dirs: if cfg!(windows) {
                ["C:\\Windows", "C:\\$Recycle.Bin"]
                    .into_iter()
                    .map(PathBuf::from)
                    .collect()
            } else {
                [PathBuf::from("/proc")].into()
            },
            ignore_dir_names: [
                ".git",
                "node_modules",
                "env",
                ".svn",
                ".hg",
                "__pycache__",
                ".vscode",
                ".idea",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            custom_actions: Vec::new(),
            sources: Vec::new(),
            config_path: PathBuf::new(),
        }
    }
}

use crate::platform::home_dir;

/// `fs::canonical`, without the `\\?\` prefix Windows' `canonicalize` adds.
fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    let canon = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return Ok(PathBuf::from(rest));
        }
    }
    Ok(canon)
}

/// C++ `ostream << double` with default precision: `%g` with 6 significant
/// digits and no trailing zeros.
fn format_g(v: f64) -> String {
    if v.is_nan() {
        return if v.is_sign_negative() { "-nan" } else { "nan" }.to_owned();
    }
    if v.is_infinite() {
        return if v < 0.0 { "-inf" } else { "inf" }.to_owned();
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0" } else { "0" }.to_owned();
    }
    const PRECISION: usize = 6;
    // The exponent after rounding to 6 significant digits decides the style
    let sci = format!("{:.*e}", PRECISION - 1, v);
    let (mantissa, exp) = sci.split_once('e').expect("exponent");
    let exp: i32 = exp.parse().expect("integer exponent");
    if exp < -4 || exp >= PRECISION as i32 {
        let mantissa = if mantissa.contains('.') {
            mantissa.trim_end_matches('0').trim_end_matches('.')
        } else {
            mantissa
        };
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", exp.abs())
    } else {
        let decimals = (PRECISION as i32 - 1 - exp) as usize;
        let fixed = format!("{v:.decimals$}");
        if fixed.contains('.') {
            fixed.trim_end_matches('0').trim_end_matches('.').to_owned()
        } else {
            fixed
        }
    }
}

impl Config {
    /// `~/.config/khala/config.ini` on Linux, `%APPDATA%\khala\config.ini` on
    /// Windows
    pub fn default_path() -> PathBuf {
        if cfg!(windows) {
            // The C++ dereferences a null pointer when APPDATA is unset
            let appdata = std::env::var_os("APPDATA").unwrap_or_default();
            PathBuf::from(appdata).join("khala").join("config.ini")
        } else {
            home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".config")
                .join("khala")
                .join("config.ini")
        }
    }

    /// The home directory (or `.` if unknown)
    pub fn default_index_roots() -> BTreeSet<PathBuf> {
        [home_dir().unwrap_or_else(|| PathBuf::from("."))].into()
    }

    /// Writes the config in the C++ format (see module docs). Index roots and
    /// ignore dirs are canonicalized; ones that can't be (they vanished) are
    /// written as they are, where the C++ would throw.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::fmt::Write as _;
        let path_str = |p: &Path| canonical(p).unwrap_or_else(|_| p.to_path_buf());
        let b = |v: bool| if v { "true" } else { "false" };
        let mut o = String::new();
        o.push_str("# Khala Launcher Configuration\n");
        o.push_str("# This file is auto-generated with defaults on first run.\n\n");
        o.push_str("# Window positioning and sizing (as percentages 0.0-1.0)\n");
        let _ = writeln!(o, "width_ratio={}", format_g(self.width_ratio));
        let _ = writeln!(o, "height_ratio={}", format_g(self.height_ratio));
        let _ = writeln!(o, "x_position={}", format_g(self.x_position));
        let _ = writeln!(o, "y_position={}\n", format_g(self.y_position));
        o.push_str("# Appearance\n");
        o.push_str("# Available themes: default-light, default-dark, tomorrow-night-eighties,\n");
        o.push_str("#                   gruvbox-dark, nord, solarized-light\n");
        o.push_str("# Custom themes can be placed in ~/.khala/themes/\n");
        let _ = writeln!(o, "theme={}", self.theme_name);
        let _ = writeln!(o, "font_name={}", self.font_name);
        let _ = writeln!(o, "font_size={}\n", self.font_size);
        o.push_str("# Behavior\n");
        let _ = writeln!(o, "quit_on_action={}", b(self.quit_on_action));
        let _ = writeln!(o, "editor={}", self.editor);
        let _ = writeln!(o, "file_manager={}", self.file_manager);
        let _ = writeln!(o, "default_shell={}\n", self.default_shell);
        if !self.frecency {
            o.push_str("# Rank often and recently picked results higher\n");
            o.push_str("frecency=false\n\n");
        }
        o.push_str("# Background mode (Windows)\n");
        o.push_str("# When enabled, app starts hidden and registers a global hotkey\n");
        let _ = writeln!(o, "background_mode={}", b(self.background_mode));
        o.push_str("# Hotkey format: modifier keys + key (e.g., Alt+Space, Ctrl+Shift+K)\n");
        let _ = writeln!(o, "hotkey={}", self.hotkey);
        o.push_str("# Hotkey to quit the application (In background mode, Esc only hides)\n");
        let _ = writeln!(o, "quit_hotkey={}\n", self.quit_hotkey);
        o.push_str("# Indexing \n");
        o.push_str(
            "# Multiple index_root entries can be specified for indexing multiple locations\n",
        );
        for root in &self.index_roots {
            let _ = writeln!(o, "index_root={}", path_str(root).display());
        }
        for dir in &self.ignore_dirs {
            let _ = writeln!(o, "ignore_dir={}", path_str(dir).display());
        }
        for name in &self.ignore_dir_names {
            let _ = writeln!(o, "ignore_dir_name={name}");
        }
        o.push('\n');
        std::fs::write(path, o)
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
    let mut cfg = Config {
        config_path: path.to_path_buf(),
        ..Config::default()
    };
    let mut warnings = Vec::new();
    let config_dir = path.parent().unwrap_or_else(|| Path::new(""));

    // First run: write the defaults and carry on (themes and commands still
    // need loading). Failing to write is not fatal.
    if !path.exists() {
        let _ = std::fs::create_dir_all(config_dir);
        let _ = cfg.save(path);
    }

    let ini = Ini::parse(path);

    cfg.width_ratio = ini.f64_or("width_ratio", cfg.width_ratio);
    cfg.height_ratio = ini.f64_or("height_ratio", cfg.height_ratio);
    cfg.x_position = ini.f64_or("x_position", cfg.x_position);
    cfg.y_position = ini.f64_or("y_position", cfg.y_position);
    cfg.font_name = ini.string_or("font_name", cfg.font_name);
    cfg.font_size = ini.i32_or("font_size", cfg.font_size);
    cfg.theme_name = ini.string_or("theme", cfg.theme_name);
    // A missing theme keeps the built-in colors (the C++ only logs it)
    if let Ok(theme) = load_theme_over(
        &cfg.theme_name,
        &[data_dir.join("themes"), config_dir.join("themes")],
        cfg.theme.clone(),
    ) {
        cfg.theme = theme;
    }

    cfg.quit_on_action = ini.bool_or("quit_on_action", cfg.quit_on_action);
    cfg.editor = ini.string_or("editor", cfg.editor);
    cfg.file_manager = ini.string_or("file_manager", cfg.file_manager);
    cfg.default_shell = ini.string_or("default_shell", cfg.default_shell);
    cfg.frecency = ini.bool_or("frecency", cfg.frecency);

    cfg.background_mode = ini.bool_or("background_mode", cfg.background_mode);
    cfg.hotkey = ini.hotkey("hotkey").unwrap_or(cfg.hotkey);
    cfg.quit_hotkey = ini.hotkey("quit_hotkey").unwrap_or(cfg.quit_hotkey);

    cfg.index_roots = ini.dirs_or("index_root", cfg.index_roots, &mut warnings);
    cfg.ignore_dirs = ini.dirs_or("ignore_dir", cfg.ignore_dirs, &mut warnings);
    for name in ini.all("ignore_dir_name") {
        if !name.is_empty() {
            cfg.ignore_dir_names.insert(name.to_owned());
        }
    }

    cfg.custom_actions = load_custom_actions(
        &[data_dir.join("commands"), config_dir.join("commands")],
        &cfg,
    );
    cfg.sources = crate::sources::load_sources(
        &[data_dir.join("sources"), config_dir.join("sources")],
        &cfg.default_shell,
        &mut warnings,
    );

    ConfigLoadResult {
        config: cfg,
        warnings,
    }
}

/// Reads `*.ini` from each dir in order; a later file with the same stem
/// replaces an earlier one (user commands override installed ones). Entries
/// need a title and a shell command. Then drops hotkeys that are reserved,
/// clash with the global/quit hotkey or duplicate an earlier command's
/// (the C++ only logs these).
///
/// The C++ keeps the actions in an `unordered_map`, so their order is
/// unspecified; here they are sorted by file stem.
fn load_custom_actions(dirs: &[PathBuf], cfg: &Config) -> Vec<CustomActionDef> {
    let mut by_stem: BTreeMap<String, CustomActionDef> = BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file = entry.path();
            if file.extension().and_then(|e| e.to_str()) != Some("ini") {
                continue;
            }
            let Some(stem) = file.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            let ini = Ini::parse(&file);
            let title = ini.string_or("title", String::new());
            let shell_cmd = ini.string_or("shell_cmd", String::new());
            if title.is_empty() || shell_cmd.is_empty() {
                continue;
            }
            let action_type = match ini.last("action_type") {
                Some("file") => ActionType::File,
                Some("directory") => ActionType::Directory,
                _ => ActionType::Utility,
            };
            let shell = ini.string_or("shell", String::new());
            by_stem.insert(
                stem,
                CustomActionDef {
                    title,
                    description: ini.string_or("description", String::new()),
                    shell_cmd,
                    action_type,
                    stdout_to_clipboard: ini.bool_or("stdout_to_clipboard", false),
                    shell: (!shell.is_empty()).then_some(shell),
                    hotkey: ini.hotkey("hotkey"),
                },
            );
        }
    }

    let mut actions: Vec<CustomActionDef> = by_stem.into_values().collect();
    let mut used: Vec<KeyCombo> = Vec::new();
    for action in &mut actions {
        let Some(hk) = action.hotkey else { continue };
        let reserved = (hk.modifiers.is_empty()
            && matches!(
                hk.key,
                Key::Up
                    | Key::Down
                    | Key::Left
                    | Key::Right
                    | Key::Tab
                    | Key::Escape
                    | Key::Enter
                    | Key::Home
                    | Key::End
                    | Key::Backspace
                    | Key::Delete
            ))
            || (hk.modifiers == Modifiers::CTRL && matches!(hk.key, Key::Digit(_)));
        if reserved || hk == cfg.hotkey || hk == cfg.quit_hotkey || used.contains(&hk) {
            action.hotkey = None;
        } else {
            used.push(hk);
        }
    }
    actions
}

/// Loads theme `name` from the first of `theme_dirs` that has it. Colors the
/// file doesn't set (or sets unparsably) keep the [`Theme::default`] values.
pub fn load_theme(name: &str, theme_dirs: &[PathBuf]) -> Result<Theme, String> {
    load_theme_over(name, theme_dirs, Theme::default())
}

fn load_theme_over(name: &str, theme_dirs: &[PathBuf], base: Theme) -> Result<Theme, String> {
    for dir in theme_dirs {
        let file = dir.join(format!("{name}.ini"));
        if !file.is_file() {
            continue;
        }
        let ini = Ini::parse(&file);
        let color =
            |key: &str, default: Color| ini.last(key).and_then(parse_color).unwrap_or(default);
        return Ok(Theme {
            input_background: color("input_background_color", base.input_background),
            background: color("background_color", base.background),
            border: color("border_color", base.border),
            text: color("text_color", base.text),
            selection: color("selection_color", base.selection),
            selection_text: color("selection_text_color", base.selection_text),
            description: color("description_color", base.description),
            selection_description: color("selection_description_color", base.selection_description),
        });
    }
    Err(format!("Theme '{name}' not found"))
}

/// The C++ `parse_ini`: `key=value` lines, split at the first `=`. Nothing is
/// trimmed (`font_size = 14` has the key `font_size `, which nobody reads);
/// empty lines, lines starting with `#` and lines without `=` are skipped.
/// Repeated keys are kept in file order. Deviation: a trailing `\r` is
/// stripped from every line.
pub(crate) struct Ini(Vec<(String, String)>);

impl Ini {
    fn parse(path: &Path) -> Self {
        let text = std::fs::read(path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        Self::parse_str(&text)
    }

    pub(crate) fn parse_str(text: &str) -> Self {
        let entries = text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .filter_map(|line| line.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        Self(entries)
    }

    fn all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> {
        self.0
            .iter()
            .filter(move |(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn last<'a>(&'a self, key: &'a str) -> Option<&'a str> {
        self.all(key).last()
    }

    pub(crate) fn string_or(&self, key: &str, default: String) -> String {
        self.last(key).map(str::to_owned).unwrap_or(default)
    }

    pub(crate) fn bool_or(&self, key: &str, default: bool) -> bool {
        self.last(key).map_or(default, |v| v == "true" || v == "1")
    }

    fn i32_or(&self, key: &str, default: i32) -> i32 {
        self.last(key).and_then(c_int).unwrap_or(default)
    }

    fn f64_or(&self, key: &str, default: f64) -> f64 {
        self.last(key).and_then(c_double).unwrap_or(default)
    }

    fn hotkey(&self, key: &str) -> Option<KeyCombo> {
        self.last(key).and_then(|v| v.parse().ok())
    }

    /// Existing directories, canonicalized; warns about the others. Falls
    /// back to `default` if none are left.
    fn dirs_or(
        &self,
        key: &str,
        default: BTreeSet<PathBuf>,
        warnings: &mut Vec<String>,
    ) -> BTreeSet<PathBuf> {
        let mut values = self.all(key).peekable();
        if values.peek().is_none() {
            return default;
        }
        let mut result = BTreeSet::new();
        for value in values {
            let dir = Path::new(value);
            if !dir.exists() {
                warnings.push(format!("Config: {key} path does not exist: {value}"));
            } else if !dir.is_dir() {
                warnings.push(format!("Config: {key} path is not a directory: {value}"));
            } else if let Ok(canon) = canonical(dir) {
                result.insert(canon);
            }
        }
        if result.is_empty() { default } else { result }
    }
}

/// `std::stoi`: leading whitespace, optional sign, digits; trailing garbage
/// is ignored, no digits or overflow fail.
fn c_int(s: &str) -> Option<i32> {
    let s = s.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let (sign, rest) = match s.as_bytes().first()? {
        b'-' => (-1i64, &s[1..]),
        b'+' => (1, &s[1..]),
        _ => (1, s),
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let magnitude: i64 = rest[..digits].parse().ok()?;
    i32::try_from(sign * magnitude).ok()
}

/// `std::stod` (decimal forms, `inf`, `nan`): the longest valid prefix after
/// leading whitespace; no number or out-of-range fail. Hex floats (`0x1p3`)
/// are not supported: they read as `0`.
fn c_double(s: &str) -> Option<f64> {
    let s = s.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let b = s.as_bytes();
    let mut i = 0;
    if matches!(b.first(), Some(b'+' | b'-')) {
        i += 1;
    }
    let lower = s[i..].to_ascii_lowercase();
    if lower.starts_with("inf") || lower.starts_with("nan") {
        let negative = b[0] == b'-';
        let value = if lower.starts_with("inf") {
            f64::INFINITY
        } else {
            f64::NAN
        };
        return Some(if negative { -value } else { value });
    }
    let int_digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    i += int_digits;
    let mut frac_digits = 0;
    if b.get(i) == Some(&b'.') {
        frac_digits = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        i += 1 + frac_digits;
    }
    if int_digits + frac_digits == 0 {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let exp_digits = b[j..].iter().take_while(|c| c.is_ascii_digit()).count();
        if exp_digits > 0 {
            i = j + exp_digits;
        }
    }
    let value: f64 = s[..i].parse().ok()?;
    // strtod reports overflow with ERANGE, which stod turns into an exception
    value.is_finite().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g_formatting() {
        for (v, s) in [
            (0.5, "0.5"),
            (0.03, "0.03"),
            (0.6, "0.6"),
            (1.0, "1"),
            (1.0 / 3.0, "0.333333"),
            (0.1 + 0.2, "0.3"),
            (123456.0, "123456"),
            (1234567.0, "1.23457e+06"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (-0.2, "-0.2"),
            (1.5, "1.5"),
            (0.0, "0"),
            (100000.0, "100000"),
            (999999.5, "1e+06"),
            (2.0 / 3.0, "0.666667"),
            (1e100, "1e+100"),
            (f64::INFINITY, "inf"),
        ] {
            assert_eq!(format_g(v), s, "{v}");
        }
    }

    #[test]
    fn c_number_parsing() {
        assert_eq!(c_int("14"), Some(14));
        assert_eq!(c_int("  -3x"), Some(-3));
        assert_eq!(c_int("+7"), Some(7));
        assert_eq!(c_int("abc"), None);
        assert_eq!(c_int(""), None);
        assert_eq!(c_int("99999999999"), None);
        assert_eq!(c_int("12.7"), Some(12));
        assert_eq!(c_double("0.5abc"), Some(0.5));
        assert_eq!(c_double(" .5"), Some(0.5));
        assert_eq!(c_double("1e-1"), Some(0.1));
        assert_eq!(c_double("1e"), Some(1.0));
        assert_eq!(c_double("-"), None);
        assert_eq!(c_double("."), None);
        assert_eq!(c_double("abc"), None);
        assert_eq!(c_double(""), None);
        assert_eq!(c_double("1e999"), None);
        assert_eq!(c_double("inf"), Some(f64::INFINITY));
    }

    fn rgba(c: Color) -> [f32; 4] {
        [c.r, c.g, c.b, c.a]
    }

    #[test]
    fn colors() {
        assert_eq!(rgba(parse_color("#fff").unwrap()), [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(rgba(parse_color("#000").unwrap()), [0.0, 0.0, 0.0, 1.0]);
        let c = parse_color("#4D99FF80").unwrap();
        assert!((c.r - 0x4d as f32 / 255.0).abs() < 1e-6);
        assert!((c.a - 128.0 / 255.0).abs() < 1e-6);
        // #RGBA shorthand
        let c = parse_color("#f008").unwrap();
        assert_eq!((c.r, c.g, c.b), (1.0, 0.0, 0.0));
        assert!((c.a - 0x88 as f32 / 255.0).abs() < 1e-6);
        // from_chars reads the valid prefix of a component
        let c = parse_color("#1g1g1g").unwrap();
        assert!((c.r - 1.0 / 255.0).abs() < 1e-6);
        for bad in [
            "",
            "fff",
            "#",
            "#ff",
            "#fffff",
            "#fffffffff",
            "#gggggg",
            "#12345z",
        ] {
            let r = parse_color(bad);
            if bad == "#12345z" {
                assert!(r.is_some()); // prefix quirk again: "5z" reads as 5
            } else {
                assert!(r.is_none(), "{bad}");
            }
        }
    }

    #[test]
    fn crlf_config_theme_and_commands() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("cfg");
        std::fs::create_dir_all(cfg_dir.join("themes")).unwrap();
        std::fs::create_dir_all(cfg_dir.join("commands")).unwrap();
        std::fs::write(
            cfg_dir.join("themes").join("mine.ini"),
            "# comment\r\nbackground_color=#102030\r\ntext_color=#405060\r\n",
        )
        .unwrap();
        std::fs::write(
            cfg_dir.join("commands").join("c.ini"),
            "title=T\r\nshell_cmd=echo hi\r\naction_type=file\r\nhotkey=Ctrl+Shift+K\r\nshell=bash\r\n",
        )
        .unwrap();
        let path = cfg_dir.join("config.ini");
        std::fs::write(
            &path,
            "theme=mine\r\nfont_name=Mono\r\nfont_size=13\r\nquit_on_action=false\r\n\
             hotkey=Alt+F1\r\neditor=vim\r\nwidth_ratio=0.4\r\n",
        )
        .unwrap();
        let empty = dir.path().join("empty");
        let r = load_config_from(&path, &empty);
        assert!(r.warnings.is_empty());
        let c = r.config;
        assert_eq!(c.theme_name, "mine");
        assert_eq!(c.font_name, "Mono");
        assert_eq!(c.font_size, 13);
        assert!(!c.quit_on_action);
        assert_eq!(c.editor, "vim");
        assert_eq!(c.width_ratio, 0.4);
        assert_eq!(c.hotkey, "Alt+F1".parse().unwrap());
        assert_eq!(c.theme.background, parse_color("#102030").unwrap());
        assert_eq!(c.theme.text, parse_color("#405060").unwrap());
        assert_eq!(c.custom_actions.len(), 1);
        let a = &c.custom_actions[0];
        assert_eq!(a.shell_cmd, "echo hi");
        assert_eq!(a.action_type, ActionType::File);
        assert_eq!(a.shell.as_deref(), Some("bash"));
        assert_eq!(a.hotkey, Some("Ctrl+Shift+K".parse().unwrap()));
    }

    #[test]
    fn custom_action_hotkey_validation() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("cfg");
        std::fs::create_dir_all(cfg_dir.join("commands")).unwrap();
        for (name, hk) in [
            ("a", "Escape"),
            ("b", "Ctrl+3"),
            ("c", "Alt+Space"),
            ("d", "Ctrl+Q"),
            ("e", "Ctrl+J"),
            ("f", "Ctrl+J"),
        ] {
            std::fs::write(
                cfg_dir.join("commands").join(format!("{name}.ini")),
                format!("title={name}\nshell_cmd=true\nhotkey={hk}\n"),
            )
            .unwrap();
        }
        let path = cfg_dir.join("config.ini");
        let r = load_config_from(&path, &dir.path().join("none"));
        let hk: Vec<_> = r
            .config
            .custom_actions
            .iter()
            .map(|a| (a.title.as_str(), a.hotkey.is_some()))
            .collect();
        assert_eq!(
            hk,
            [
                ("a", false),
                ("b", false),
                ("c", false),
                ("d", false),
                ("e", true),
                ("f", false)
            ]
        );
    }

    #[test]
    fn theme_lookup() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_theme("nope", &[dir.path().to_path_buf()]).is_err());
        std::fs::write(dir.path().join("t.ini"), "border_color=#ffffff\nbad=x\n").unwrap();
        let t = load_theme("t", &[dir.path().join("missing"), dir.path().to_path_buf()]).unwrap();
        assert_eq!(t.border, parse_color("#fff").unwrap());
        assert_eq!(t.text, Theme::default().text);
    }

    #[cfg(windows)]
    #[test]
    fn windows_defaults() {
        let c = Config::default();
        assert_eq!(c.default_shell, "cmd.exe");
        assert!(c.ignore_dirs.contains(Path::new("C:\\Windows")));
        assert!(c.ignore_dirs.contains(Path::new("C:\\$Recycle.Bin")));
        assert_eq!(c.ignore_dirs.len(), 2);
        assert!(Config::default_path().ends_with("khala\\config.ini"));
    }

    #[cfg(unix)]
    #[test]
    fn unix_defaults() {
        let c = Config::default();
        assert_eq!(c.default_shell, "sh");
        assert_eq!(c.ignore_dirs, [PathBuf::from("/proc")].into());
        assert!(Config::default_path().ends_with(".config/khala/config.ini"));
    }
}
