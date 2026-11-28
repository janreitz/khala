//! Platform helpers: paths, clipboard, launching things, autostart.
//!
//! Ports the `platform` namespace from `src/utility_linux.cpp` and
//! `src/utility_win32.cpp`.
//!
//! Clipboard: on X11 and Wayland the clipboard content is owned by the
//! process that set it and disappears when that process exits. Khala often
//! quits right after copying (`quit_on_action`), so copying must survive
//! that, as it does in the C++ (check how it does it, e.g. a helper process
//! such as `wl-copy`/`xclip`, or `arboard` with a daemonized owner).

use std::path::{Path, PathBuf};

/// The bytes the index stores for a path: `OsStr::as_encoded_bytes`, i.e.
/// raw bytes on Unix and WTF-8 on Windows.
pub fn path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

/// Inverse of [`path_bytes`]. Only valid for bytes that came from
/// `path_bytes` in this process (true for everything in the index).
pub fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    // SAFETY: the bytes were produced by `as_encoded_bytes` on this platform
    // in this process, which is the requirement of `from_encoded_bytes_unchecked`.
    PathBuf::from(unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(bytes) })
}

/// For display: lossy UTF-8
pub fn display_path(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn home_dir() -> Option<PathBuf> {
    todo!()
}

pub fn temp_dir() -> PathBuf {
    todo!()
}

/// `~/.local/share/khala` on Linux, `%APPDATA%\khala` on Windows
pub fn user_data_dir() -> PathBuf {
    todo!()
}

/// Installed data (themes, commands), e.g. `/usr/local/share/khala`
pub fn khala_data_dir() -> PathBuf {
    todo!()
}

pub fn history_path() -> PathBuf {
    todo!()
}

/// Must keep working after the process exits (see module docs).
pub fn copy_to_clipboard(content: &str) -> Result<(), String> {
    let _ = content;
    todo!()
}

/// Runs `args[0]` with the remaining arguments, detached.
pub fn run_command(args: &[String]) -> Result<(), String> {
    let _ = args;
    todo!()
}

/// Runs `cmd` with `shell`, setting `FILEPATH`, `FILENAME`, `PARENT_DIR` and
/// `EXTENSION` when `path` is given. With `stdout_to_clipboard`, waits for it
/// and copies its stdout.
pub fn run_custom_command(
    cmd: &str,
    path: Option<&Path>,
    stdout_to_clipboard: bool,
    shell: &str,
) -> Result<(), String> {
    let _ = (cmd, path, stdout_to_clipboard, shell);
    todo!()
}

pub fn open_file(path: &Path, editor: &str) -> Result<(), String> {
    let _ = (path, editor);
    todo!()
}

pub fn open_directory(path: &Path, file_manager: &str) -> Result<(), String> {
    let _ = (path, file_manager);
    todo!()
}

/// Registers or removes khala from login autostart. Linux:
/// `~/.config/autostart/khala.desktop`; Windows: the `Run` registry key.
pub fn setup_autostart(enable: bool) -> Result<(), String> {
    let _ = enable;
    todo!()
}

pub fn is_autostart_enabled() -> bool {
    todo!()
}
