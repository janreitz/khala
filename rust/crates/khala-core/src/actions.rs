//! Commands the user can run, and the list items that offer them.
//!
//! Ports `src/actions.{h,cpp}`. [`Item`] is `ui::Item` from the C++; it lives
//! here because file actions and global actions produce items.

use crate::config::{ActionType, Config, CustomActionDef};
use crate::keys::{Key, KeyCombo, Modifiers};
use crate::platform;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct CustomCommand {
    /// The selected file or directory, exposed to the command as `FILEPATH`,
    /// `FILENAME`, `PARENT_DIR` and `EXTENSION` environment variables
    pub path: Option<PathBuf>,
    pub shell_cmd: String,
    pub shell: String,
    pub stdout_to_clipboard: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Noop,
    OpenFile(PathBuf),
    /// A content search match: the file, at a 1-based line. Opened like
    /// [`Command::OpenFile`]; frontends that can, go to the line.
    OpenFileAt {
        path: PathBuf,
        line: u64,
    },
    OpenDirectory(PathBuf),
    RemoveFile(PathBuf),
    RemoveFileRecursive(PathBuf),
    CopyPathToClipboard(PathBuf),
    CopyContentToClipboard(PathBuf),
    ReloadIndex,
    CopyIsoTimestamp,
    CopyUnixTimestamp,
    CopyUuid,
    Custom(CustomCommand),
    /// Copies this text (a commit hash, a branch name, a custom source
    /// item's title, URL or id)
    CopyText(String),
    /// A custom source item's action, see [`crate::sources`]
    Source(crate::sources::SourceCommand),
}

/// What a command asks the app to do afterwards
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Quit,
    HideWindow,
    ReloadIndex,
}

/// One row in the result list
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub title: String,
    pub description: String,
    /// Set for file and directory results
    pub path: Option<PathBuf>,
    pub command: Command,
    /// Shown in the row; runs the command directly when pressed
    pub hotkey: Option<KeyCombo>,
}

fn file_item(title: &str, description: &str, command: Command, hotkey: Option<KeyCombo>) -> Item {
    Item {
        title: title.to_string(),
        description: description.to_string(),
        path: None,
        command,
        hotkey,
    }
}

fn custom_item(def: &CustomActionDef, path: Option<&Path>, config: &Config) -> Item {
    Item {
        title: def.title.clone(),
        description: def.description.clone(),
        path: None,
        command: Command::Custom(CustomCommand {
            path: path.map(Path::to_path_buf),
            shell_cmd: def.shell_cmd.clone(),
            shell: def
                .shell
                .clone()
                .unwrap_or_else(|| config.default_shell.clone()),
            stdout_to_clipboard: def.stdout_to_clipboard,
        }),
        hotkey: def.hotkey,
    }
}

fn custom_items<'a>(
    config: &'a Config,
    action_type: ActionType,
    path: Option<&'a Path>,
) -> impl Iterator<Item = Item> + 'a {
    config
        .custom_actions
        .iter()
        .filter(move |def| def.action_type == action_type)
        .map(move |def| custom_item(def, path, config))
}

/// Context menu entries for a file or directory: the built-in actions plus
/// custom actions of the matching `ActionType`, in the C++ order.
pub fn make_file_actions(path: &Path, config: &Config) -> Vec<Item> {
    let ctrl_c = KeyCombo::new(Key::Letter('c'), Modifiers::CTRL);
    let path_buf = || path.to_path_buf();

    if path.is_dir() {
        let mut items = vec![
            file_item(
                "Open Directory",
                &config.file_manager,
                Command::OpenDirectory(path_buf()),
                None,
            ),
            file_item(
                "Remove Directory",
                "",
                Command::RemoveFile(path_buf()),
                None,
            ),
            file_item(
                "Remove Directory Recursive",
                "",
                Command::RemoveFileRecursive(path_buf()),
                None,
            ),
            file_item(
                "Copy Path to Clipboard",
                "",
                Command::CopyPathToClipboard(path_buf()),
                Some(ctrl_c),
            ),
        ];
        items.extend(custom_items(config, ActionType::Directory, Some(path)));
        return items;
    }

    let mut items = vec![
        file_item(
            "Open File",
            &config.editor,
            Command::OpenFile(path_buf()),
            None,
        ),
        file_item("Remove File", "", Command::RemoveFile(path_buf()), None),
        file_item(
            "Copy Path to Clipboard",
            "",
            Command::CopyPathToClipboard(path_buf()),
            Some(ctrl_c),
        ),
        file_item(
            "Copy Content to Clipboard",
            "",
            Command::CopyContentToClipboard(path_buf()),
            Some(KeyCombo::new(
                Key::Letter('c'),
                Modifiers::CTRL | Modifiers::SHIFT,
            )),
        ),
    ];
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        items.push(file_item(
            "Open Containing Folder",
            "",
            Command::OpenDirectory(parent.to_path_buf()),
            Some(KeyCombo::new(Key::Enter, Modifiers::CTRL)),
        ));
    }
    items.extend(custom_items(config, ActionType::File, Some(path)));
    items
}

/// Entries for command search (`>`): built-in utilities plus custom
/// `Utility` actions.
pub fn global_actions(config: &Config) -> Vec<Item> {
    let mut items = vec![
        file_item(
            "Reload Index",
            "Start a fresh filesystem scan",
            Command::ReloadIndex,
            None,
        ),
        file_item(
            "Copy ISO Timestamp",
            "Copy current time in ISO 8601 format",
            Command::CopyIsoTimestamp,
            None,
        ),
        file_item(
            "Copy Unix Timestamp",
            "Copy current Unix timestamp (seconds since epoch)",
            Command::CopyUnixTimestamp,
            None,
        ),
        file_item(
            "Copy UUID",
            "Generate and copy a new UUID v4",
            Command::CopyUuid,
            None,
        ),
    ];
    items.extend(custom_items(config, ActionType::Utility, None));
    items
}

/// `2024-05-06T07:08:09Z` for seconds since the Unix epoch (UTC)
pub fn iso_timestamp(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs = unix_secs.rem_euclid(86_400);
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// Formats random bytes as a UUID v4 (`xxxxxxxx-xxxx-4xxx-[89ab]xxx-xxxxxxxxxxxx`)
pub fn uuid_v4(mut bytes: [u8; 16]) -> String {
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let mut out = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn unix_now() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

fn path_err(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

/// Like C++ `fs::remove`: removes a file or an empty directory; a missing
/// path is not an error.
fn remove(path: &Path) -> std::io::Result<()> {
    let result = match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) => Err(e),
    };
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Like C++ `fs::remove_all`; symlinks are removed, not followed.
fn remove_all(path: &Path) -> std::io::Result<()> {
    let result = match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) => Err(e),
    };
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Runs `command`. `Ok(None)` means it ran and the app applies
/// `quit_on_action`; `Ok(Some(effect))` asks for that effect instead;
/// `Err` is shown to the user.
pub fn process_command(command: &Command, config: &Config) -> Result<Option<Effect>, String> {
    match command {
        Command::Noop => {}
        Command::OpenFile(path) | Command::OpenFileAt { path, .. } => {
            platform::open_file(path, &config.editor)?
        }
        Command::OpenDirectory(path) => platform::open_directory(path, &config.file_manager)?,
        Command::RemoveFile(path) => remove(path).map_err(|e| path_err(path, e))?,
        Command::RemoveFileRecursive(path) => remove_all(path).map_err(|e| path_err(path, e))?,
        Command::CopyPathToClipboard(path) => platform::copy_to_clipboard(&path.to_string_lossy())?,
        Command::CopyContentToClipboard(path) => {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("Could not read file: {}: {e}", path.display()))?;
            platform::copy_to_clipboard(&String::from_utf8_lossy(&bytes))?
        }
        Command::ReloadIndex => return Ok(Some(Effect::ReloadIndex)),
        Command::CopyIsoTimestamp => platform::copy_to_clipboard(&iso_timestamp(unix_now()))?,
        Command::CopyUnixTimestamp => platform::copy_to_clipboard(&unix_now().to_string())?,
        Command::CopyUuid => {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(|e| format!("No random numbers: {e}"))?;
            platform::copy_to_clipboard(&uuid_v4(bytes))?
        }
        Command::Custom(custom) => platform::run_custom_command(
            &custom.shell_cmd,
            custom.path.as_deref(),
            custom.stdout_to_clipboard,
            &custom.shell,
        )?,
        Command::CopyText(text) => platform::copy_to_clipboard(text)?,
        Command::Source(source) => {
            if source.shell_cmd.is_empty() {
                return Err("The source has no action".into());
            }
            platform::spawn_detached(source.command())
                .map_err(|e| format!("Source action failed: {}: {e}", source.shell_cmd))?
        }
    }
    Ok(None)
}
