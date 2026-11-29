//! Turning ranked symbols (`khala_core::symbols`) into list items and rows.

use crate::files::shown_path;
use khala_core::actions::{Command, Item};
use khala_core::grep::GrepMatch;
use khala_core::platform::{display_path, path_bytes};
use khala_core::symbols::{Symbol, kind_info};
use std::path::PathBuf;

/// Symbol rows beyond this aren't listed (the status still counts them)
pub const MAX_ROWS: usize = 1000;

/// One symbol search row, kept next to the items (`State::symbol_rows`) so
/// frontends can draw the kind column and location themselves
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolRow {
    pub name: String,
    /// ctags' kind name; `khala_core::symbols::kind_info` has its label
    pub kind: String,
    /// The path as shown (relative to its root if asked to)
    pub shown: String,
    /// Where the definition is, as a content search match without ranges:
    /// the preview marks and scrolls to it like a grep hit
    pub hit: GrepMatch,
}

/// `order` (indices into `symbols`, best first) as items and rows. An item
/// opens its file at the definition.
pub fn convert_symbols(
    symbols: &[Symbol],
    order: &[usize],
    relative_to: &[PathBuf],
) -> (Vec<Item>, Vec<SymbolRow>) {
    order
        .iter()
        .map(|&i| {
            let s = &symbols[i];
            let path = s.path.to_path_buf();
            let shown = display_path(path_bytes(shown_path(&path, relative_to)));
            let item = Item {
                title: s.name.clone(),
                description: format!("{}  {shown}:{}", kind_info(&s.kind).0, s.line),
                path: Some(path.clone()),
                command: Command::OpenFileAt {
                    path: path.clone(),
                    line: s.line,
                },
                hotkey: None,
            };
            let row = SymbolRow {
                name: s.name.clone(),
                kind: s.kind.clone(),
                shown,
                hit: GrepMatch {
                    path,
                    line: s.line,
                    text: s.name.clone(),
                    ranges: Vec::new(),
                },
            };
            (item, row)
        })
        .unzip()
}

/// A failed index is one item saying why
pub fn error_item(error: &str) -> Item {
    Item {
        title: format!("\u{26a0} {error}"),
        description: String::new(),
        path: None,
        command: Command::Noop,
        hotkey: None,
    }
}

// The paths in these tests are Unix paths
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Arc;

    #[test]
    fn rows_open_the_definition_and_show_relative_paths() {
        let symbols = vec![
            Symbol {
                name: "main".into(),
                kind: "function".into(),
                path: Arc::from(Path::new("/r/src/main.rs")),
                line: 12,
                scope: None,
            },
            Symbol {
                name: "Config".into(),
                kind: "struct".into(),
                path: Arc::from(Path::new("/r/src/config.rs")),
                line: 3,
                scope: None,
            },
        ];
        let (items, rows) = convert_symbols(&symbols, &[1, 0], &[PathBuf::from("/r")]);
        assert_eq!(rows[0].name, "Config");
        assert_eq!(rows[0].shown, "src/config.rs");
        assert_eq!(rows[0].hit.line, 3);
        assert_eq!(items[0].description, "struct  src/config.rs:3");
        assert_eq!(
            items[1].command,
            Command::OpenFileAt {
                path: "/r/src/main.rs".into(),
                line: 12
            }
        );
        let (_, rows) = convert_symbols(&symbols, &[0], &[]);
        assert_eq!(rows[0].shown, "/r/src/main.rs");
    }
}
