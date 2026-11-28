//! File search query history.
//!
//! Ports `load_history`/`save_history` from `src/utility.cpp`: one query per
//! line, oldest first, at most the last [`MAX_HISTORY`] entries are saved.
//! Same file location (`platform::history_path`) and format, so the Rust and
//! C++ builds can share it.

use std::path::Path;

pub const MAX_HISTORY: usize = 1000;

/// Missing or unreadable file means empty history, not an error.
/// Empty lines are skipped, like the C++.
pub fn load_history(path: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&bytes)
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Writes the last [`MAX_HISTORY`] entries, creating parent directories.
pub fn save_history(path: &Path, history: &[String]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let start = history.len().saturating_sub(MAX_HISTORY);
    let mut out = String::new();
    for entry in &history[start..] {
        out.push_str(entry);
        out.push('\n');
    }
    std::fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn missing_file_is_empty() {
        let dir = tmp();
        assert!(load_history(&dir.path().join("nope.txt")).is_empty());
    }

    #[test]
    fn round_trip() {
        let dir = tmp();
        let path = dir.path().join("sub").join("history.txt");
        let h: Vec<String> = ["first", "second thing", "dritte äö"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        save_history(&path, &h).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "first\nsecond thing\ndritte äö\n"
        );
        assert_eq!(load_history(&path), h);
    }

    #[test]
    fn only_last_1000_saved() {
        let dir = tmp();
        let path = dir.path().join("history.txt");
        let h: Vec<String> = (0..1500).map(|i| format!("q{i}")).collect();
        save_history(&path, &h).unwrap();
        let loaded = load_history(&path);
        assert_eq!(loaded.len(), MAX_HISTORY);
        assert_eq!(loaded[0], "q500");
        assert_eq!(loaded[999], "q1499");
    }

    #[test]
    fn empty_lines_skipped() {
        let dir = tmp();
        let path = dir.path().join("h.txt");
        std::fs::write(&path, "a\n\nb\n").unwrap();
        assert_eq!(load_history(&path), ["a", "b"]);
    }
}
