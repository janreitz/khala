//! Turning ranked file paths into list items. Ports
//! `ui::convert_file_results_to_items` (`src/ui.cpp`) and
//! `serialize_file_info` (`src/utility.cpp`).

use khala_core::actions::{Command, Item};
use khala_core::grep::{GrepMatch, GrepUpdate};
use khala_core::platform::{display_path, path_bytes, path_from_bytes};
use khala_core::ranker::FileResult;
use std::path::{Path, PathBuf};

/// `relative_to`: index roots to show paths relative to (the longest one
/// containing a path wins); empty for absolute paths, as in the C++
pub fn convert_file_results(results: &[FileResult], relative_to: &[PathBuf]) -> Vec<Item> {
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
                title: format!(
                    "{icon} {}",
                    display_path(path_bytes(shown_path(&path, relative_to)))
                ),
                description: serialize_file_info(&path),
                path: Some(path),
                command,
                hotkey: None,
            }
        })
        .collect()
}

/// One content search row: a single match, or with grouping all matches
/// in one file. Kept next to the items (`State::grep_rows`) so frontends
/// can draw the matches themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepRow {
    pub path: PathBuf,
    /// The path as shown (relative to its root if asked to)
    pub shown: String,
    /// In file order as rg reports them, at least one
    pub hits: Vec<GrepMatch>,
}

/// Content search results as items and rows, one per match or with `group`
/// one per file (in the order rg found them). An item opens its file at its
/// (first) match. A failed search is one item saying why, and no rows.
pub fn convert_grep_update(
    update: &GrepUpdate,
    relative_to: &[PathBuf],
    group: bool,
) -> (Vec<Item>, Vec<GrepRow>) {
    if let Some(error) = &update.error {
        let item = Item {
            title: format!("\u{26a0} {error}"),
            description: String::new(),
            path: None,
            command: Command::Noop,
            hotkey: None,
        };
        return (vec![item], vec![]);
    }
    let mut rows: Vec<GrepRow> = Vec::new();
    let mut row_of: std::collections::HashMap<&Path, usize> = std::collections::HashMap::new();
    for m in &update.matches {
        if group && let Some(&i) = row_of.get(m.path.as_path()) {
            rows[i].hits.push(m.clone());
            continue;
        }
        row_of.insert(&m.path, rows.len());
        rows.push(GrepRow {
            path: m.path.clone(),
            shown: display_path(path_bytes(shown_path(&m.path, relative_to))),
            hits: vec![m.clone()],
        });
    }
    let items = rows.iter().map(|row| grep_item(row, group)).collect();
    (items, rows)
}

fn grep_item(row: &GrepRow, group: bool) -> Item {
    let first = &row.hits[0];
    let title = if group {
        let n = row.hits.len();
        format!(
            "{}  ({n} {})",
            row.shown,
            if n == 1 { "match" } else { "matches" }
        )
    } else {
        format!("{}:{}  {}", row.shown, first.line, first.text.trim())
    };
    Item {
        title,
        description: String::new(),
        path: Some(row.path.clone()),
        command: Command::OpenFileAt {
            path: row.path.clone(),
            line: first.line,
        },
        hotkey: None,
    }
}

/// `path` relative to the longest of `roots` that contains it. A root that
/// is the filesystem root (`/`, `C:\`) doesn't shorten anything, so paths
/// below it stay absolute; so do paths outside all roots.
pub(crate) fn shown_path<'a>(path: &'a Path, roots: &[PathBuf]) -> &'a Path {
    roots
        .iter()
        .filter(|root| root.parent().is_some())
        .filter_map(|root| path.strip_prefix(root).ok())
        .filter(|rel| !rel.as_os_str().is_empty())
        // The longest root leaves the shortest remainder
        .min_by_key(|rel| rel.as_os_str().len())
        .unwrap_or(path)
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
        let items = convert_file_results(&results, &[]);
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

    #[test]
    fn grep_rows_per_match_or_per_file() {
        let hit = |path: &str, line| GrepMatch {
            path: path.into(),
            line,
            text: format!("  text {line}"),
            ranges: vec![(2, 6)],
        };
        let update = GrepUpdate {
            query: "text".into(),
            matches: vec![hit("/r/a.rs", 1), hit("/r/b.rs", 4), hit("/r/a.rs", 9)],
            done: true,
            ..GrepUpdate::default()
        };
        let roots = [PathBuf::from("/r")];
        let (items, rows) = convert_grep_update(&update, &roots, false);
        assert_eq!(rows.len(), 3);
        assert_eq!(items[0].title, format!("a.rs:1  text 1"));
        assert_eq!(
            items[2].command,
            Command::OpenFileAt {
                path: "/r/a.rs".into(),
                line: 9
            }
        );

        // Grouped: in the order the files came, all their matches
        let (items, rows) = convert_grep_update(&update, &roots, true);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].shown.as_str(), rows[0].hits.len()), ("a.rs", 2));
        assert_eq!(rows[0].hits[1].line, 9);
        assert_eq!(items[0].title, "a.rs  (2 matches)");
        assert_eq!(items[1].title, "b.rs  (1 match)");
        assert_eq!(
            items[0].command,
            Command::OpenFileAt {
                path: "/r/a.rs".into(),
                line: 1
            }
        );

        let failed = GrepUpdate {
            error: Some("regex parse error".into()),
            ..GrepUpdate::default()
        };
        let (items, rows) = convert_grep_update(&failed, &roots, true);
        assert!(items[0].title.contains("regex parse error") && rows.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn paths_relative_to_roots() {
        let roots: Vec<PathBuf> = vec!["/work".into(), "/work/proj".into(), "/".into()];
        let shown = |p: &str| shown_path(Path::new(p), &roots).to_path_buf();
        // The longest containing root
        assert_eq!(shown("/work/proj/src/a.rs"), PathBuf::from("src/a.rs"));
        assert_eq!(shown("/work/other.txt"), PathBuf::from("other.txt"));
        // `/` doesn't count, and a root itself stays absolute
        assert_eq!(shown("/etc/hosts"), PathBuf::from("/etc/hosts"));
        assert_eq!(shown("/work"), PathBuf::from("/work"));
        // Prefixes are whole components
        assert_eq!(shown("/workshop/x"), PathBuf::from("/workshop/x"));
        assert_eq!(shown("/etc/x"), shown_path(Path::new("/etc/x"), &[]));
    }
}
