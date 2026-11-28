//! Installed applications, for app search (`!` prefix).
//!
//! Ports `scan_app_infos` from `src/utility_linux.cpp` (freedesktop
//! `.desktop` files in the XDG data dirs) and `src/utility_win32.cpp` (Start
//! Menu shortcuts). Same filtering (hidden/NoDisplay entries etc.) and same
//! handling of `Exec` field codes as the C++.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationInfo {
    pub name: String,
    pub description: String,
    /// Shell command that launches the app
    pub exec_command: String,
    /// The `.desktop` file or shortcut it came from
    pub app_info_path: PathBuf,
}

pub fn scan_app_infos() -> Vec<ApplicationInfo> {
    todo!()
}
