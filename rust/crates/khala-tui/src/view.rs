//! Drawing and hit-testing, fzf style: the prompt is the bottom row (or the
//! top with `--reverse`), the status line is next to it and the results
//! fill the rest with the best match nearest the prompt.
//!
//! Colors come from the terminal palette, not the GUI theme: a terminal user
//! expects their terminal's colors.

use khala_app::layout::{format_file_count, pagination_text};
use khala_app::{App, AppMode, State};
use khala_core::actions::Item;
use khala_core::highlight::match_positions;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const PROMPT: &str = "> ";
const MARKER_WIDTH: u16 = 2;
const SELECTED_BG: Color = Color::Indexed(238);
const ELLIPSIS: char = '\u{2026}';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewOptions {
    /// Prompt on top, best match first, like `fzf --reverse`
    pub reverse: bool,
    /// Show `Ctrl+1`..`Ctrl+0` hints. Only terminals with the keyboard
    /// enhancement protocol can send Ctrl+digit.
    pub ctrl_digit_hints: bool,
}

/// Where the rows of the screen go
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub area: Rect,
    pub reverse: bool,
}

impl Layout {
    pub fn new(area: Rect, reverse: bool) -> Self {
        Self { area, reverse }
    }

    /// How many result rows fit (everything but prompt and status line)
    pub fn list_rows(&self) -> usize {
        usize::from(self.area.height.saturating_sub(2))
    }

    pub fn prompt_y(&self) -> u16 {
        if self.reverse {
            self.area.y
        } else {
            self.area.bottom().saturating_sub(1)
        }
    }

    pub fn status_y(&self) -> Option<u16> {
        (self.area.height >= 2).then(|| {
            if self.reverse {
                self.area.y + 1
            } else {
                self.area.bottom() - 2
            }
        })
    }

    /// Screen row of the `k`-th visible result (0 is the first visible one)
    pub fn item_y(&self, k: usize) -> Option<u16> {
        if k >= self.list_rows() {
            return None;
        }
        let k = k as u16;
        Some(if self.reverse {
            self.area.y + 2 + k
        } else {
            self.area.bottom() - 3 - k
        })
    }

    /// The visible-result position shown on screen row `y`
    pub fn row_at(&self, y: u16) -> Option<usize> {
        if y < self.area.y || y >= self.area.bottom() || self.list_rows() == 0 {
            return None;
        }
        let k = if self.reverse {
            y.checked_sub(self.area.y + 2)?
        } else {
            (self.area.bottom() - 3).checked_sub(y)?
        };
        (usize::from(k) < self.list_rows()).then_some(usize::from(k))
    }
}

/// One character of a title with whether the query matched it. Control
/// characters (file names may contain any) are replaced so they can't mess up
/// the terminal.
pub type Cell = (char, bool);

/// `positions` are byte offsets, like `match_positions` returns them; a
/// character is highlighted when any of its bytes is.
pub fn highlight_cells(text: &str, positions: &[usize]) -> Vec<Cell> {
    text.char_indices()
        .map(|(i, c)| {
            let end = i + c.len_utf8();
            let lo = positions.partition_point(|&p| p < i);
            let hit = positions.get(lo).is_some_and(|&p| p < end);
            (if c.is_control() { '\u{fffd}' } else { c }, hit)
        })
        .collect()
}

fn cells_width(cells: &[Cell]) -> usize {
    cells.iter().map(|(c, _)| c.width().unwrap_or(0)).sum()
}

/// Cuts `cells` to `max_width` columns, ending in an ellipsis if it cut
pub fn fit_cells(mut cells: Vec<Cell>, max_width: usize) -> Vec<Cell> {
    if cells_width(&cells) <= max_width {
        return cells;
    }
    let budget = max_width.saturating_sub(1);
    let mut used = 0;
    let mut keep = 0;
    for (c, _) in &cells {
        let w = c.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        used += w;
        keep += 1;
    }
    cells.truncate(keep);
    if max_width > 0 {
        cells.push((ELLIPSIS, false));
    }
    cells
}

/// Groups equally styled neighbours into spans
pub fn spans_from_cells(cells: &[Cell], base: Style, highlight: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut run = String::new();
    let mut run_hit = false;
    let mut flush = |run: &mut String, hit: bool| {
        if !run.is_empty() {
            spans.push(Span::styled(
                std::mem::take(run),
                if hit { base.patch(highlight) } else { base },
            ));
        }
    };
    for &(c, hit) in cells {
        if hit != run_hit {
            flush(&mut run, run_hit);
            run_hit = hit;
        }
        run.push(c);
    }
    flush(&mut run, run_hit);
    spans
}

/// The part of `input` to draw in `avail` columns, scrolled so the cursor
/// (a byte offset) stays visible, and the cursor's column within it.
pub fn prompt_window(input: &str, cursor: usize, avail: usize) -> (&str, usize) {
    let cursor = cursor.min(input.len());
    let mut start = 0;
    // Keep one column free for the cursor itself
    while input[start..cursor].width() >= avail.max(1) {
        start += input[start..].chars().next().map_or(1, char::len_utf8);
    }
    (&input[start..], input[start..cursor].width())
}

fn match_style() -> Style {
    Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)
}

fn description_style(selected: bool) -> Style {
    Style::new().fg(if selected {
        Color::Gray
    } else {
        Color::DarkGray
    })
}

/// The line for one result row, `width` columns wide
pub fn item_line(
    item: &Item,
    query: Option<&[u8]>,
    width: u16,
    selected: bool,
    hint: &str,
    is_error: bool,
) -> Line<'static> {
    let width = usize::from(width);
    let marker_style = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
    let mut spans = vec![if selected {
        Span::styled("> ", marker_style)
    } else {
        Span::raw("  ")
    }];

    let hint_width = if hint.is_empty() { 0 } else { hint.width() + 1 };
    let avail = width.saturating_sub(usize::from(MARKER_WIDTH) + hint_width);
    let positions = |text: &str| {
        query
            .map(|q| match_positions(text.as_bytes(), q))
            .unwrap_or_default()
    };

    let title_base = if is_error {
        Style::new().fg(Color::Red)
    } else {
        Style::new()
    };
    let title_cells = highlight_cells(&item.title, &positions(&item.title));
    let title_width = cells_width(&title_cells);
    let title_cells = fit_cells(title_cells, avail);
    let mut used = cells_width(&title_cells);
    spans.extend(spans_from_cells(&title_cells, title_base, match_style()));

    // Description gets what the title leaves, if that's worth showing
    const GAP: usize = 2;
    if !item.description.is_empty() && title_width + GAP + 4 <= avail {
        let room = avail - used - GAP;
        let cells = fit_cells(
            highlight_cells(&item.description, &positions(&item.description)),
            room,
        );
        spans.push(Span::raw(" ".repeat(GAP)));
        used += GAP + cells_width(&cells);
        spans.extend(spans_from_cells(
            &cells,
            description_style(selected),
            match_style(),
        ));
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

fn placeholder(state: &State) -> String {
    let files = state
        .last_file_update
        .as_ref()
        .map_or(0, |update| update.total_files);
    format!(
        "Search {} files... (prefix > for utility actions, ! for applications)",
        format_file_count(files)
    )
}

/// The info line next to the prompt
pub fn status_line(state: &State) -> Line<'static> {
    let dim = Style::new().fg(Color::DarkGray);
    match &state.mode {
        AppMode::FileSearch { .. } => {
            let Some(update) = state
                .last_file_update
                .as_ref()
                .filter(|u| u.total_files > 0)
            else {
                return Line::default();
            };
            let (icon, color) = if update.scan_complete {
                ("\u{2713}", Color::Green)
            } else {
                ("\u{27f3}", Color::Yellow)
            };
            let files = format_file_count(update.total_files);
            let text = if state.input.is_empty() {
                format!(" {files} files")
            } else {
                let mut text = format!(" {}/{files}", format_file_count(update.total_matches));
                let pages = pagination_text(
                    state.visible_offset,
                    state.max_visible_items,
                    state.items.len(),
                    update.total_matches,
                );
                if !pages.is_empty() {
                    text.push_str("  ");
                    text.push_str(&pages);
                }
                text
            };
            Line::from(vec![
                Span::raw(" "),
                Span::styled(icon, Style::new().fg(color)),
                Span::styled(text, dim),
            ])
        }
        AppMode::ContextMenu { .. } => Line::styled("  Enter: run  Left: back  Esc: quit", dim),
        AppMode::AppSearch { .. } | AppMode::CommandSearch { .. } => {
            Line::styled(format!("  {}", state.items.len()), dim)
        }
        AppMode::Error => Line::default(),
    }
}

/// Draws the whole screen
pub fn render(frame: &mut Frame, app: &App, options: ViewOptions) {
    let area = frame.area();
    let layout = Layout::new(area, options.reverse);
    let state = app.state();
    let query = app.highlight_query();
    let cursor = draw(
        frame.buffer_mut(),
        &layout,
        state,
        query.as_deref(),
        options,
    );
    if let Some(position) = cursor {
        frame.set_cursor_position(position);
    }
}

/// Draws into `buf`; returns where the text cursor goes, if it is shown
fn draw(
    buf: &mut Buffer,
    layout: &Layout,
    state: &State,
    query: Option<&[u8]>,
    options: ViewOptions,
) -> Option<Position> {
    let area = layout.area;
    if area.width == 0 || area.height == 0 {
        return None;
    }

    // Results
    for k in 0..layout.list_rows() {
        let index = state.visible_offset + k;
        let (Some(item), Some(y)) = (state.items.get(index), layout.item_y(k)) else {
            break;
        };
        let selected = index == state.selected;
        let hint = match item.hotkey {
            Some(hotkey) => hotkey.to_string(),
            None if options.ctrl_digit_hints && k < 10 && !state.has_errors() => {
                format!("Ctrl+{}", (k + 1) % 10)
            }
            None => String::new(),
        };
        let line = item_line(item, query, area.width, selected, &hint, state.has_errors());
        let row = Rect::new(area.x, y, area.width, 1);
        if selected {
            buf.set_style(row, Style::new().bg(SELECTED_BG));
        }
        buf.set_line(area.x, y, &line, area.width);
    }

    // Status line
    if let Some(y) = layout.status_y() {
        buf.set_line(area.x, y, &status_line(state), area.width);
    }

    // Prompt
    let y = layout.prompt_y();
    let prompt_style = Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD);
    match &state.mode {
        AppMode::Error => {
            let text = format!(
                "Encountered {} error(s). Press any key to dismiss.",
                state.items.len()
            );
            buf.set_stringn(
                area.x,
                y,
                text,
                usize::from(area.width),
                Style::new().fg(Color::Red),
            );
            None
        }
        AppMode::ContextMenu { title, .. } => {
            buf.set_stringn(area.x, y, PROMPT, usize::from(area.width), prompt_style);
            let title = format!("{title} \u{203a} Actions");
            let room = usize::from(area.width.saturating_sub(MARKER_WIDTH));
            let cells = fit_cells(highlight_cells(&title, &[]), room);
            let line = Line::from(spans_from_cells(
                &cells,
                Style::new().add_modifier(Modifier::BOLD),
                Style::new(),
            ));
            buf.set_line(
                area.x + MARKER_WIDTH,
                y,
                &line,
                area.width - MARKER_WIDTH.min(area.width),
            );
            None
        }
        _ => {
            buf.set_stringn(area.x, y, PROMPT, usize::from(area.width), prompt_style);
            let avail = usize::from(area.width.saturating_sub(MARKER_WIDTH));
            let x = area.x + MARKER_WIDTH.min(area.width);
            if state.input.is_empty() {
                buf.set_stringn(
                    x,
                    y,
                    placeholder(state),
                    avail,
                    Style::new().fg(Color::DarkGray),
                );
                return Some(Position::new(x.min(area.right() - 1), y));
            }
            let (visible, col) = prompt_window(&state.input, state.cursor, avail);
            buf.set_stringn(x, y, visible, avail, Style::new());
            let col = u16::try_from(col).unwrap_or(u16::MAX);
            Some(Position::new(
                x.saturating_add(col).min(area.right() - 1),
                y,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khala_app::{AppOptions, Input};
    use khala_core::config::Config;
    use khala_core::keys::{Key, KeyCombo, Modifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn rect(w: u16, h: u16) -> Rect {
        Rect::new(0, 0, w, h)
    }

    #[test]
    fn layout_math() {
        let l = Layout::new(rect(30, 10), false);
        assert_eq!(l.list_rows(), 8);
        assert_eq!((l.prompt_y(), l.status_y()), (9, Some(8)));
        assert_eq!(l.item_y(0), Some(7));
        assert_eq!(l.item_y(7), Some(0));
        assert_eq!(l.item_y(8), None);
        for k in 0..8 {
            assert_eq!(l.row_at(l.item_y(k).unwrap()), Some(k));
        }
        assert_eq!(l.row_at(8), None);
        assert_eq!(l.row_at(9), None);
        assert_eq!(l.row_at(10), None);

        let r = Layout::new(rect(30, 10), true);
        assert_eq!((r.prompt_y(), r.status_y()), (0, Some(1)));
        assert_eq!(r.item_y(0), Some(2));
        assert_eq!(r.item_y(7), Some(9));
        for k in 0..8 {
            assert_eq!(r.row_at(r.item_y(k).unwrap()), Some(k));
        }
        assert_eq!(r.row_at(0), None);
        assert_eq!(r.row_at(1), None);

        let tiny = Layout::new(rect(30, 1), false);
        assert_eq!(tiny.list_rows(), 0);
        assert_eq!((tiny.prompt_y(), tiny.status_y()), (0, None));
        assert_eq!(tiny.row_at(0), None);
    }

    #[test]
    fn cells_follow_byte_positions() {
        // 'é' is two bytes; hitting either highlights it
        let cells = highlight_cells("aéb", &[1]);
        assert_eq!(cells, vec![('a', false), ('é', true), ('b', false)]);
        let cells = highlight_cells("aéb", &[0, 3]);
        assert_eq!(cells, vec![('a', true), ('é', false), ('b', true)]);
        assert_eq!(highlight_cells("a\tb", &[])[1].0, '\u{fffd}');
    }

    #[test]
    fn fitting_uses_display_width() {
        let cells = highlight_cells("abcdef", &[]);
        assert_eq!(fit_cells(cells.clone(), 6), cells);
        let fitted = fit_cells(cells, 4);
        assert_eq!(
            fitted.iter().map(|c| c.0).collect::<String>(),
            "abc\u{2026}"
        );
        // wide characters are two columns
        let wide = fit_cells(highlight_cells("日本語", &[]), 5);
        assert_eq!(wide.iter().map(|c| c.0).collect::<String>(), "日本\u{2026}");
        assert_eq!(cells_width(&wide), 5);
        assert!(fit_cells(highlight_cells("abc", &[]), 0).is_empty());
    }

    #[test]
    fn spans_group_runs() {
        let base = Style::new();
        let hl = match_style();
        let cells = highlight_cells("abcd", &[1, 2]);
        let spans = spans_from_cells(&cells, base, hl);
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].content, "a");
        assert_eq!(spans[1].content, "bc");
        assert_eq!(spans[1].style, base.patch(hl));
        assert_eq!(spans[2].content, "d");
        assert!(spans_from_cells(&[], base, hl).is_empty());
    }

    #[test]
    fn prompt_scrolls_with_cursor() {
        assert_eq!(prompt_window("hello", 5, 10), ("hello", 5));
        assert_eq!(prompt_window("hello", 2, 10), ("hello", 2));
        // cursor at the end of a long input: drop the head
        assert_eq!(prompt_window("abcdefghij", 10, 5), ("ghij", 4));
        // wide chars count double
        let (shown, col) = prompt_window("日本語", "日本語".len(), 5);
        assert_eq!((shown, col), ("本語", 4));
        // cursor in the middle keeps the text after it visible
        let (shown, col) = prompt_window("abcdefghij", 6, 4);
        assert_eq!((shown, col), ("defghij", 3));
    }

    // ----- rendering through a real App -----

    struct Fixture {
        app: App,
        _dir: tempfile::TempDir,
    }

    fn fixture(files: &[&str], apps: Vec<khala_core::apps::ApplicationInfo>) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        for f in files {
            let path = root.join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let config = Config {
            index_roots: [root].into(),
            ..Config::default()
        };
        let app = App::new(
            config,
            AppOptions {
                history_path: Some(dir.path().join("history.txt")),
                desktop_apps: Some(apps),
                ..AppOptions::default()
            },
            Arc::new(|| {}),
        );
        Fixture { app, _dir: dir }
    }

    /// Polls until `done` holds for the state
    fn settle(app: &mut App, done: impl Fn(&State) -> bool) {
        let start = Instant::now();
        while !done(app.state()) {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            app.poll_results();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn type_text(app: &mut App, text: &str) {
        app.handle(Input::Text(text.into()));
    }

    fn screen(app: &App, w: u16, h: u16, options: ViewOptions) -> (Vec<String>, Option<Position>) {
        let (rows, cursor, _) = screen_buffer(app, w, h, options);
        (rows, cursor)
    }

    fn screen_buffer(
        app: &App,
        w: u16,
        h: u16,
        options: ViewOptions,
    ) -> (Vec<String>, Option<Position>, Buffer) {
        // The real entry point, through a test backend
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render(f, app, options)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        // `render` only places the cursor; ask `draw` where it goes
        let area = Rect::new(0, 0, w, h);
        let query = app.highlight_query();
        let cursor = draw(
            &mut Buffer::empty(area),
            &Layout::new(area, options.reverse),
            app.state(),
            query.as_deref(),
            options,
        );
        let rows = (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        (rows, cursor, buffer)
    }

    const OPTS: ViewOptions = ViewOptions {
        reverse: false,
        ctrl_digit_hints: true,
    };

    #[test]
    fn renders_file_results_with_prompt_at_bottom() {
        let mut fx = fixture(&["alpha.txt", "beta.txt", "docs/alphabet.md"], vec![]);
        fx.app.handle(Input::Viewport {
            max_visible_items: 6,
        });
        settle(&mut fx.app, |s| {
            s.last_file_update
                .as_ref()
                .is_some_and(|u| u.scan_complete && u.total_files >= 3)
        });
        // Matching runs on the full path, so the temp dir prefix may add
        // matches (e.g. on Windows); the two files rank first either way.
        type_text(&mut fx.app, "alph");
        settle(&mut fx.app, |s| {
            matches!(&s.mode, AppMode::FileSearch { query } if query == "alph")
                && s.last_file_update
                    .as_ref()
                    .is_some_and(|u| u.query == "alph" && u.scan_complete)
                && s.items.len() >= 2
                && s.items[..2].iter().all(|i| i.title.contains("alpha"))
        });
        let total_matches = fx
            .app
            .state()
            .last_file_update
            .as_ref()
            .unwrap()
            .total_matches;

        let (rows, cursor) = screen(&fx.app, 80, 8, OPTS);
        assert_eq!(rows.len(), 8);
        assert!(rows[7].starts_with("> alph"), "{rows:?}");
        assert_eq!(cursor, Some(Position::new(6, 7)));
        // status line: scan complete icon, matches/files
        assert!(
            rows[6].contains('\u{2713}') && rows[6].contains(&format!("{total_matches}/")),
            "{rows:?}"
        );
        // best match nearest the prompt, selected with a marker and a hint
        assert!(rows[5].starts_with("> "), "{rows:?}");
        assert!(rows[5].contains("alpha"), "{rows:?}");
        assert!(rows[5].ends_with("Ctrl+1"), "{rows:?}");
        assert!(rows[4].starts_with("  "), "{rows:?}");
        assert!(rows[4].ends_with("Ctrl+2"), "{rows:?}");
        assert!(rows[0].is_empty());

        // matched characters are highlighted (the icon is two columns wide,
        // so look for the column instead of using the string index)
        let (_, _, buffer) = screen_buffer(&fx.app, 80, 8, OPTS);
        let start = (0..76u16)
            .find(|&x| {
                (0..5)
                    .map(|i| buffer[(x + i, 5)].symbol())
                    .collect::<String>()
                    == "alpha"
            })
            .unwrap();
        assert_eq!(buffer[(start, 5)].fg, Color::Green);
        assert_eq!(buffer[(start + 3, 5)].fg, Color::Green);
        assert_ne!(buffer[(start + 4, 5)].fg, Color::Green);
        assert_eq!(buffer[(0, 5)].bg, SELECTED_BG);
        assert_ne!(buffer[(0, 4)].bg, SELECTED_BG);
    }

    #[test]
    fn reverse_layout_puts_prompt_on_top() {
        let mut fx = fixture(&["alpha.txt"], vec![]);
        settle(&mut fx.app, |s| s.last_file_update.is_some());
        type_text(&mut fx.app, "alpha");
        settle(&mut fx.app, |s| {
            s.items
                .first()
                .is_some_and(|i| i.title.contains("alpha.txt"))
        });
        let opts = ViewOptions {
            reverse: true,
            ctrl_digit_hints: false,
        };
        let (rows, cursor) = screen(&fx.app, 80, 6, opts);
        assert!(rows[0].starts_with("> alpha"), "{rows:?}");
        assert_eq!(cursor, Some(Position::new(7, 0)));
        assert!(
            rows[2].starts_with("> ") && rows[2].contains("alpha.txt"),
            "{rows:?}"
        );
        assert!(!rows[2].contains("Ctrl+"), "{rows:?}");
    }

    #[test]
    fn empty_input_shows_placeholder_and_cursor_at_start() {
        let fx = fixture(&[], vec![]);
        let (rows, cursor) = screen(&fx.app, 90, 5, OPTS);
        assert!(rows[4].starts_with("> Search 0 files..."), "{rows:?}");
        assert_eq!(cursor, Some(Position::new(2, 4)));
    }

    #[test]
    fn app_search_shows_name_and_description() {
        let apps = vec![khala_core::apps::ApplicationInfo {
            name: "Frobnicator".into(),
            description: "Frobs things".into(),
            exec_command: "true".into(),
            app_info_path: std::path::PathBuf::new(),
        }];
        let mut fx = fixture(&[], apps);
        type_text(&mut fx.app, "!frob");
        let (rows, _) = screen(&fx.app, 60, 5, OPTS);
        assert!(rows[4].starts_with("> !frob"), "{rows:?}");
        assert!(rows[2].contains("Frobnicator  Frobs things"), "{rows:?}");
        assert!(rows[2].ends_with("Ctrl+1"), "{rows:?}");
    }

    #[test]
    fn error_mode_and_context_menu() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("note.txt"), "x").unwrap();
        let config = Config {
            index_roots: [root].into(),
            ..Config::default()
        };
        let mut app = App::new(
            config,
            AppOptions {
                history_path: Some(dir.path().join("h.txt")),
                desktop_apps: Some(vec![]),
                startup_errors: vec!["bad config line".into()],
                ..AppOptions::default()
            },
            Arc::new(|| {}),
        );
        let (rows, cursor) = screen(&app, 70, 5, OPTS);
        assert!(rows[4].starts_with("Encountered 1 error(s)"), "{rows:?}");
        assert!(rows[2].contains("bad config line"), "{rows:?}");
        assert!(!rows[2].contains("Ctrl+"), "{rows:?}");
        assert_eq!(cursor, None);

        // any key dismisses, then open the context menu of the file
        app.handle(Input::Key(KeyCombo::new(Key::Enter, Modifiers::NONE)));
        type_text(&mut app, "note");
        settle(&mut app, |s| {
            matches!(&s.mode, AppMode::FileSearch { query } if query == "note")
                && s.items.len() == 1
        });
        app.handle(Input::Key(KeyCombo::new(Key::Tab, Modifiers::NONE)));
        assert!(matches!(app.state().mode, AppMode::ContextMenu { .. }));
        let (rows, cursor) = screen(&app, 80, 14, OPTS);
        assert!(
            rows[13].contains("note.txt") && rows[13].contains("Actions"),
            "{rows:?}"
        );
        assert!(rows[12].contains("Left: back"), "{rows:?}");
        assert_eq!(cursor, None);
        // action items with their own hotkeys show them
        assert!(rows.iter().any(|r| r.contains("Remove File")), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("Ctrl+")), "{rows:?}");
    }

    #[test]
    fn long_titles_are_cut_and_hint_stays_right() {
        let item = Item {
            title: "x".repeat(100),
            description: "desc".into(),
            path: None,
            command: khala_core::actions::Command::Noop,
            hotkey: None,
        };
        let line = item_line(&item, None, 30, false, "Ctrl+1", false);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text.width(), 30);
        assert!(text.ends_with("Ctrl+1"));
        assert!(text.contains('\u{2026}'));
        assert!(!text.contains("desc"));
    }
}
