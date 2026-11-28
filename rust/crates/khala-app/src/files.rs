//! Turning ranked file paths into list items. Ports
//! `ui::convert_file_results_to_items` (`src/ui.cpp`) and
//! `serialize_file_info` (`src/utility.cpp`).

use khala_core::actions::{Command, Item};
use khala_core::platform::{display_path, path_bytes, path_from_bytes};
use khala_core::ranker::FileResult;
use std::path::Path;

pub fn convert_file_results(results: &[FileResult]) -> Vec<Item> {
    results
        .iter()
        .map(|result| {
            let path = path_from_bytes(&result.path);
            let (icon, command) = if path.is_dir() {
                ("\u{1f4c1}", Command::OpenDirectory(path.clone()))
            } else {
                ("\u{1f4c4}", Command::OpenFile(path.clone()))
            };
            Item {
                title: format!("{icon} {}", display_path(path_bytes(&path))),
                description: serialize_file_info(&path),
                path: Some(path),
                command,
                hotkey: None,
            }
        })
        .collect()
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "K", "M", "G", "T", "P"];
    let mut unit = 0;
    let mut size = bytes as f64;
    while size >= 1024.0 && unit < 5 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes}B")
    } else {
        format!("{size:.1}{}", UNITS[unit])
    }
}

/// The OS error text without Rust's ` (os error N)` suffix, like
/// `std::error_code::message()`
fn error_message(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(i) => text[..i].to_owned(),
        None => text,
    }
}

#[cfg(unix)]
fn type_and_permissions(meta: &std::fs::Metadata) -> (char, String) {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let ft = meta.file_type();
    let type_char = if ft.is_dir() {
        'd'
    } else if ft.is_symlink() {
        'l'
    } else if ft.is_block_device() {
        'b'
    } else if ft.is_char_device() {
        'c'
    } else if ft.is_fifo() {
        'p'
    } else if ft.is_socket() {
        's'
    } else {
        '-'
    };
    let mode = meta.permissions().mode();
    let perms = "rwxrwxrwx"
        .chars()
        .enumerate()
        .map(|(i, c)| if mode & (0o400 >> i) != 0 { c } else { '-' })
        .collect();
    (type_char, perms)
}

#[cfg(not(unix))]
fn type_and_permissions(meta: &std::fs::Metadata) -> (char, String) {
    // Like MSVC's std::filesystem: everything is executable, read-only files
    // lose the write bits.
    let type_char = if meta.is_dir() { 'd' } else { '-' };
    let perms = if meta.permissions().readonly() {
        "r-xr-xr-x"
    } else {
        "rwxrwxrwx"
    };
    (type_char, perms.to_owned())
}

/// `-rw-r--r--     1.5K  Nov 28 14:03`, like the C++. Errors become
/// `Error: <message>`.
pub fn serialize_file_info(path: &Path) -> String {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) => return format!("Error: {}", error_message(&e)),
    };
    let (type_char, perms) = type_and_permissions(&meta);
    let size = if meta.is_file() {
        format_size(meta.len())
    } else {
        "   -".to_owned()
    };
    let time = meta
        .modified()
        .map(|t| {
            chrono::DateTime::<chrono::Local>::from(t)
                .format("%b %d %H:%M")
                .to_string()
        })
        .unwrap_or_default();
    format!("{type_char}{perms}  {size:>6}  {time}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0B");
        assert_eq!(format_size(1023), "1023B");
        assert_eq!(format_size(1536), "1.5K");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0M");
    }

    #[test]
    fn missing_file_info_is_error() {
        let info = serialize_file_info(Path::new("/nonexistent/khala-test/x"));
        assert!(info.starts_with("Error: "), "{info}");
        assert!(!info.contains("os error"), "{info}");
    }

    #[test]
    fn file_and_dir_info_and_items() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, vec![0u8; 2048]).unwrap();
        let info = serialize_file_info(&file);
        assert!(info.starts_with('-'), "{info}");
        assert!(info.contains("  2.0K  "), "{info}");
        assert_eq!(info.len(), 1 + 9 + 2 + 6 + 2 + 12, "{info}");
        let dinfo = serialize_file_info(dir.path());
        assert!(dinfo.starts_with('d'), "{dinfo}");
        assert!(dinfo.contains("     -  "), "{dinfo}");

        let results = [
            FileResult {
                path: path_bytes(&file).to_vec(),
                score: 1.0,
            },
            FileResult {
                path: path_bytes(dir.path()).to_vec(),
                score: 0.5,
            },
        ];
        let items = convert_file_results(&results);
        assert_eq!(items.len(), 2);
        assert!(items[0].title.starts_with("\u{1f4c4} "));
        assert_eq!(items[0].command, Command::OpenFile(file.clone()));
        assert_eq!(items[0].path.as_deref(), Some(file.as_path()));
        assert!(items[1].title.starts_with("\u{1f4c1} "));
        assert_eq!(
            items[1].command,
            Command::OpenDirectory(dir.path().to_path_buf())
        );
    }
}
