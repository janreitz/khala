//! File search query history.
//!
//! Ports `load_history`/`save_history` from `src/utility.cpp`: one query per
//! line, oldest first, at most the last [`MAX_HISTORY`] entries are saved.
//! Same file location (`platform::history_path`) and format, so the Rust and
//! C++ builds can share it.

use std::path::Path;

pub const MAX_HISTORY: usize = 1000;

/// Missing or unreadable file means empty history, not an error.
pub fn load_history(path: &Path) -> Vec<String> {
    let _ = path;
    todo!()
}

pub fn save_history(path: &Path, history: &[String]) -> std::io::Result<()> {
    let _ = (path, history);
    todo!()
}
