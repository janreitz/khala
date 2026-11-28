//! Commands the user can run, and the list items that offer them.
//!
//! Ports `src/actions.{h,cpp}`. [`Item`] is `ui::Item` from the C++; it lives
//! here because file actions and global actions produce items.

use crate::config::Config;
use crate::keys::KeyCombo;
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

/// Context menu entries for a file or directory: the built-in actions plus
/// custom actions of the matching `ActionType`, in the C++ order.
pub fn make_file_actions(path: &Path, config: &Config) -> Vec<Item> {
    let _ = (path, config);
    todo!()
}

/// Entries for command search (`>`): built-in utilities plus custom
/// `Utility` actions.
pub fn global_actions(config: &Config) -> Vec<Item> {
    let _ = config;
    todo!()
}

/// Runs `command`. `Ok(None)` means it ran and the app applies
/// `quit_on_action`; `Ok(Some(effect))` asks for that effect instead;
/// `Err` is shown to the user.
pub fn process_command(command: &Command, config: &Config) -> Result<Option<Effect>, String> {
    let _ = (command, config);
    todo!()
}
