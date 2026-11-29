//! Drawing symbol search rows: a coloured kind column, the name with the
//! query's matches highlighted, and `file:line` dim on the right.

use crate::view::{
    Cell, MARKER_WIDTH, SELECTED_BG, cells_width, description_style, fit_cells, fit_cells_left,
    highlight_cells, match_style, spans_from_cells,
};
use khala_app::symbols::SymbolRow;
use khala_core::highlight::match_positions;
use khala_core::symbols::{KIND_LABEL_WIDTH, KindClass, kind_info};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// The kind column's colour: one per class, so functions, types,
/// constants and fields tell apart at a glance
fn kind_color(class: KindClass) -> Color {
    match class {
        KindClass::Function => Color::Blue,
        KindClass::Type => Color::Magenta,
        KindClass::Constant => Color::Yellow,
        KindClass::Member => Color::Green,
        KindClass::Local => Color::DarkGray,
    }
}

/// One symbol row, `width` columns wide. The name gets the room first; the
/// location gives way (cut from the left, where the path matters least).
pub fn symbol_row_line(
    row: &SymbolRow,
    query: Option<&[u8]>,
    width: u16,
    selected: bool,
    hint: &str,
) -> Line<'static> {
    const GAP: usize = 2;
    let width = usize::from(width);
    let marker_style = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
    let mut spans = vec![if selected {
        Span::styled("> ", marker_style)
    } else {
        Span::raw("  ")
    }];
    let hint_width = if hint.is_empty() { 0 } else { hint.width() + 1 };
    let avail = width.saturating_sub(usize::from(MARKER_WIDTH) + hint_width);

    let (label, class) = kind_info(&row.kind);
    let kind_width = (KIND_LABEL_WIDTH + 1).min(avail);
    let kind: Vec<Cell> = fit_cells(highlight_cells(label, &[]), kind_width.saturating_sub(1));
    let kind_text: String = kind.iter().map(|(c, _)| c).collect();
    spans.push(Span::styled(
        format!("{kind_text:<kind_width$}"),
        Style::new().fg(kind_color(class)),
    ));
    let mut used = kind_width;

    let positions = query
        .map(|q| match_positions(row.name.as_bytes(), q))
        .unwrap_or_default();
    let name = highlight_cells(&row.name, &positions);
    let location = format!("{}:{}", row.shown, row.hit.line);
    let rest = avail.saturating_sub(used);
    // The name keeps its full width if it can, else 60% of the room
    let name_room = if cells_width(&name) + GAP + 8 <= rest {
        cells_width(&name)
    } else {
        rest * 3 / 5
    };
    let name = fit_cells(name, name_room);
    used += cells_width(&name);
    spans.extend(spans_from_cells(&name, Style::new(), match_style()));

    let location_room = avail.saturating_sub(used + GAP);
    if location_room >= 4 {
        let location = fit_cells_left(highlight_cells(&location, &[]), location_room);
        let pad = avail - used - cells_width(&location);
        spans.push(Span::raw(" ".repeat(pad)));
        spans.extend(spans_from_cells(
            &location,
            description_style(selected),
            Style::new(),
        ));
        used = avail;
    }

    if hint_width > 0 {
        let pad = avail.saturating_sub(used) + 1;
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(hint.to_owned(), description_style(selected)));
    }
    let mut line = Line::from(spans);
    if selected {
        line = line.style(Style::new().bg(SELECTED_BG).add_modifier(Modifier::BOLD));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use khala_core::grep::GrepMatch;

    fn row(name: &str, kind: &str, shown: &str, line: u64) -> SymbolRow {
        SymbolRow {
            name: name.into(),
            kind: kind.into(),
            shown: shown.into(),
            hit: GrepMatch {
                path: shown.into(),
                line,
                text: name.into(),
                ranges: vec![],
            },
        }
    }

    fn text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn kind_name_and_location() {
        let r = row("Previewer", "struct", "src/preview.rs", 44);
        let line = symbol_row_line(&r, Some(b"preview"), 50, false, "");
        assert_eq!(
            text(&line),
            "  struct Previewer               src/preview.rs:44"
        );
        assert_eq!(line.width(), 50);
        // The kind is coloured, the match highlighted
        assert_eq!(line.spans[1].style.fg, Some(Color::Magenta));
        let hit = line.spans.iter().find(|s| s.content == "Preview").unwrap();
        assert_eq!(hit.style, match_style());

        // Narrow: the location is cut from the left, then dropped
        let line = symbol_row_line(&r, None, 30, true, "");
        assert!(
            text(&line).starts_with("> struct Previewer"),
            "{}",
            text(&line)
        );
        assert!(
            text(&line).ends_with("\u{2026}iew.rs:44"),
            "{}",
            text(&line)
        );
        assert!(line.width() <= 30);
        let line = symbol_row_line(&r, None, 18, false, "");
        assert!(line.width() <= 18, "{}", text(&line));
        assert!(!text(&line).contains(":44"));

        let r = row("main", "function", "main.rs", 3);
        let line = symbol_row_line(&r, None, 40, false, "Ctrl+1");
        assert!(text(&line).starts_with("  fn     main"), "{}", text(&line));
        assert!(text(&line).ends_with("main.rs:3 Ctrl+1"), "{}", text(&line));
        assert_eq!(line.width(), 40);
    }

    #[test]
    fn symbol_mode_previews_the_definition_line_and_counts() {
        use crate::view::{preview_target, selected_hits, status_line};
        use khala_app::{AppMode, State};
        use khala_core::actions::{Command, Item};
        use khala_core::symbols::SymbolStatus;
        let mut state = State::new(vec![], false);
        state.mode = AppMode::SymbolSearch {
            query: "pre".into(),
        };
        state.items = vec![Item {
            title: "Previewer".into(),
            description: String::new(),
            path: Some("/r/preview.rs".into()),
            command: Command::OpenFileAt {
                path: "/r/preview.rs".into(),
                line: 44,
            },
            hotkey: None,
        }];
        state.symbol_rows = vec![row("Previewer", "struct", "preview.rs", 44)];
        assert_eq!(
            preview_target(&state),
            Some(std::path::Path::new("/r/preview.rs"))
        );
        assert_eq!(selected_hits(&state).len(), 1);
        assert_eq!(selected_hits(&state)[0].line, 44);

        let status = |state: &State| text(&status_line(state));
        assert_eq!(status(&state), "\u{27f3} indexing symbols\u{2026}");
        state.last_symbol_status = Some(SymbolStatus {
            count: 1234,
            ..SymbolStatus::default()
        });
        assert!(
            status(&state).ends_with("indexing symbols\u{2026} 1.2K"),
            "{}",
            status(&state)
        );
        state.last_symbol_status = Some(SymbolStatus {
            count: 1234,
            done: true,
            ..SymbolStatus::default()
        });
        state.symbol_matches = 8;
        assert_eq!(status(&state), "\u{2713} 8/1.2K symbols");
    }
}
