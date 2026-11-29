//! Drawing and hit-testing. The prompt is the top row, with the status
//! (scan state, match count) right-aligned in it like in the GUI's input,
//! then the results, best match first; the key hints are the last row. With
//! `--bottom` it's upside down, fzf style: the results end at the prompt near
//! the bottom, the hints still last. The preview takes the right part from
//! top to bottom (a golden cut in its favour), its own hints on the last row
//! next to the others.
//!
//! Colors come from the terminal palette, not the GUI theme: a terminal user
//! expects their terminal's colors.

use crate::preview::Preview;
use khala_app::files::GrepRow;
use khala_app::layout::{format_file_count, pagination_text};
use khala_app::{App, AppMode, State};
use khala_core::actions::Item;
use khala_core::grep::GrepMatch;
use khala_core::highlight::match_positions;
use khala_core::ranker::Kinds;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const PROMPT: &str = "> ";
pub(crate) const MARKER_WIDTH: u16 = 2;
pub(crate) const SELECTED_BG: Color = Color::Indexed(238);
const ELLIPSIS: char = '\u{2026}';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewOptions {
    /// Prompt on top, best match first (the default); else at the bottom
    /// with the best match nearest it, like fzf
    pub prompt_top: bool,
    /// Show `Ctrl+1`..`Ctrl+0` hints. Only terminals with the keyboard
    /// enhancement protocol can send Ctrl+digit.
    pub ctrl_digit_hints: bool,
    /// Enter inserts instead of opening (`--emit`), see [`crate::emit`]
    pub emit: bool,
    /// The preview pane is on (Ctrl+P toggles it). It's shown when there's
    /// something to preview and the terminal is wide enough.
    pub preview: bool,
    /// The first preview line shown (clamped when drawing)
    pub preview_scroll: usize,
    /// Paths are shown relative to the search root (Ctrl+R toggles it)
    pub relative_paths: bool,
    /// Show the `ls -l`-like details of file results (Ctrl+L toggles it)
    pub file_details: bool,
    /// The key overview is open (F1; any key but scrolling closes it)
    pub help: bool,
    /// The first line of the key overview shown, when it doesn't fit
    pub help_scroll: usize,
    /// The current one of the selected content search row's matches, which
    /// the preview shows (Alt+Up/Down move it)
    pub preview_hit: usize,
    /// One content search row per file (Ctrl+G toggles it)
    pub group_matches: bool,
}

/// A key and what it does
pub type Hint = (&'static str, &'static str);

/// Always shown, at the end of the action hints
pub const HELP_HINT: Hint = ("f1", "keys");

/// Scrolling the preview, first on its hint row (PgUp/PgDn are in the F1
/// overview)
const SCROLL_HINT: Hint = ("\u{21e7}\u{2191}\u{2193}", "scroll");

/// How many content rows the preview `pane` has: all but the hint row, if
/// the screen has one (see [`Layout`])
pub fn preview_rows(pane: Rect) -> usize {
    usize::from(if pane.height >= MIN_HEIGHT_FOR_HINTS {
        pane.height - 1
    } else {
        pane.height
    })
}

/// The furthest `preview` can scroll in `pane`: its last line at the bottom
pub fn max_preview_scroll(preview: &Preview, pane: Rect) -> usize {
    preview.lines.len().saturating_sub(preview_rows(pane))
}

/// What to preview: the selected file or directory, also in its actions
pub fn preview_target(state: &State) -> Option<&Path> {
    match &state.mode {
        AppMode::FileSearch { .. }
        | AppMode::ContentSearch { .. }
        | AppMode::SymbolSearch { .. }
        | AppMode::SourceSearch { .. } => state.selected_item()?.path.as_deref(),
        AppMode::ContextMenu { selected_file, .. } => Some(selected_file),
        // The lens previews diffs: see `git_lens::preview_target`
        _ => None,
    }
}

/// The selected content search row's matches (none outside content search)
pub fn selected_hits(state: &State) -> &[GrepMatch] {
    match state.mode {
        AppMode::ContentSearch { .. } => state
            .grep_rows
            .get(state.selected)
            .map_or(&[], |row| &row.hits[..]),
        // A definition is shown like a single match
        AppMode::SymbolSearch { .. } => state
            .symbol_rows
            .get(state.selected)
            .map_or(&[], |row| std::slice::from_ref(&row.hit)),
        _ => &[],
    }
}

impl ViewOptions {
    /// The layout for `area` with these options, and the preview shown only
    /// if there's something to preview
    pub fn layout(&self, area: Rect, state: &State) -> Layout {
        Layout::with_preview(
            area,
            self.prompt_top,
            self.preview
                && (preview_target(state).is_some()
                    || crate::git_lens::has_preview(state)
                    || crate::sources::preview_row(state).is_some()),
        )
    }
}

/// `view` plus the files/dirs toggle, unless only directories are indexed
fn file_view_hints(state: &State, mut view: Vec<Hint>, kinds: Hint) -> Vec<Hint> {
    if !state.dirs_only {
        view.push(kinds);
    }
    view
}

/// The key hints, most important first, written like agentdeck's:
/// lowercase keys, symbols for Enter and Shift.
/// `actions` go under the results, `view` (toggles) on the preview's hint
/// row, or after the actions without a preview. Esc, which everyone knows,
/// is only in the F1 overview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hints {
    pub actions: Vec<Hint>,
    pub view: Vec<Hint>,
}

pub fn key_hints(state: &State, options: ViewOptions) -> Hints {
    // Fixed labels, so a hint doesn't drop out when switched; the screen
    // shows what's on
    let preview = ("ctrl+p", "preview");
    let paths = ("ctrl+r", "paths");
    let details = ("ctrl+l", "details");
    let kinds = ("ctrl+t", "files/dirs");
    let hits = ("alt+\u{2191}\u{2193}", "matches");
    let group = (
        "ctrl+g",
        if options.group_matches {
            "per match"
        } else {
            "per file"
        },
    );
    let (actions, view) = match state.mode {
        AppMode::FileSearch { .. } if options.emit => (
            vec![
                ("\u{23ce}", "insert"),
                ("alt+\u{23ce}", "cd"),
                ("ctrl+e", "edit"),
                ("tab", "actions"),
            ],
            file_view_hints(state, vec![preview, paths, details], kinds),
        ),
        AppMode::FileSearch { .. } => (
            vec![("\u{23ce}", "open"), ("tab", "actions")],
            file_view_hints(state, vec![preview, paths, details], kinds),
        ),
        AppMode::ContentSearch { .. } if options.emit => (
            vec![
                ("\u{23ce}", "insert"),
                ("alt+\u{23ce}", "cd"),
                ("ctrl+e", "edit at match"),
            ],
            vec![hits, group, preview, paths],
        ),
        AppMode::ContentSearch { .. } => (
            vec![("\u{23ce}", "open")],
            vec![hits, group, preview, paths],
        ),
        AppMode::SymbolSearch { .. } if options.emit => (
            vec![
                ("\u{23ce}", "insert"),
                ("ctrl+e", "edit at line"),
                ("ctrl+u", "usages"),
            ],
            vec![preview, paths],
        ),
        AppMode::SymbolSearch { .. } => (
            vec![("\u{23ce}", "open"), ("ctrl+u", "usages")],
            vec![preview, paths],
        ),
        AppMode::ContextMenu { .. } => (
            vec![("\u{23ce}", "run"), ("\u{2190}", "back")],
            vec![preview],
        ),
        AppMode::SourceSearch { .. } => match state.selected_item() {
            Some(item) if item.path.is_some() && options.emit => (
                vec![
                    ("\u{23ce}", "insert"),
                    ("alt+\u{23ce}", "cd"),
                    ("ctrl+e", "edit"),
                    ("tab", "actions"),
                ],
                vec![preview],
            ),
            Some(item) if item.path.is_some() => (
                vec![("\u{23ce}", "open"), ("tab", "actions")],
                vec![preview],
            ),
            _ => (vec![("\u{23ce}", "run"), ("tab", "actions")], vec![preview]),
        },
        AppMode::SourceMenu { .. } => (
            vec![("\u{23ce}", "run"), ("\u{2190}", "back")],
            vec![preview],
        ),
        AppMode::AppSearch { .. } | AppMode::CommandSearch { .. } => {
            (vec![("\u{23ce}", "run")], vec![])
        }
        AppMode::GitLens { .. } => crate::git_lens::key_hints(state, options.emit),
        AppMode::Error => (vec![("any key", "dismiss")], vec![]),
    };
    Hints { actions, view }
}

/// A hint line `width` columns wide, in one dim colour: whole hints only,
/// and `pinned` at the end whatever else has to go
fn hints_line(hints: &[Hint], width: usize, pinned: Option<Hint>) -> Line<'static> {
    let join =
        |i: usize, (key, label): Hint| format!("{}{key} {label}", if i == 0 { "" } else { "  " });
    let pinned_width = pinned.map_or(0, |p| join(1, p).width());
    let mut text = String::from(" ");
    let mut count = 0;
    for &hint in hints {
        let hint = join(count, hint);
        if text.width() + hint.width() + pinned_width > width {
            break;
        }
        text.push_str(&hint);
        count += 1;
    }
    if let Some(p) = pinned {
        let hint = join(count, p);
        if text.width() + hint.width() <= width {
            text.push_str(&hint);
        }
    }
    Line::styled(text, Style::new().fg(Color::DarkGray))
}

/// Every key, by topic, for the F1 overview
pub fn help_sections(options: ViewOptions) -> Vec<(&'static str, Vec<Hint>)> {
    let enter: Vec<Hint> = if options.emit {
        vec![
            ("\u{23ce}", "insert the path into the command line"),
            ("alt+\u{23ce}", "cd to it (a file: its directory)"),
            ("ctrl+e", "open it in $EDITOR"),
        ]
    } else {
        vec![("\u{23ce}", "open it")]
    };
    vec![
        (
            "Selected result",
            enter
                .into_iter()
                .chain([
                    ("tab, \u{2192}", "all its actions (\u{2190} back)"),
                    ("ctrl+1..0", "the 1st..10th row, at once"),
                    ("ctrl+x", "forget it (rank it as if never picked)"),
                ])
                .collect(),
        ),
        (
            "Moving",
            vec![
                ("\u{2191}\u{2193}", "through the results"),
                ("\u{21e7}\u{2191}\u{2193}", "scroll the preview a line"),
                ("pgup/pgdn", "scroll the preview a page"),
                (
                    "alt+\u{2191}\u{2193}",
                    "the previous/next match (#) or hunk (@) in the preview",
                ),
            ],
        ),
        (
            "View",
            vec![
                ("ctrl+p", "show/hide the preview"),
                ("ctrl+r", "paths relative to the search root/absolute"),
                ("ctrl+l", "show/hide file details"),
                ("ctrl+t", "files only, directories only, both"),
            ],
        ),
        (
            "Search",
            vec![
                (">", "utility actions (as the first character)"),
                ("!", "applications"),
                ("#", "file contents, with ripgrep (a regex)"),
                (";", "custom sources; ;name only the one with that prefix"),
                ("ctrl+g", "  one row per file / per match"),
                ("esc, ctrl+c", "quit"),
            ],
        ),
        (
            "Code",
            vec![
                (":", "definitions (functions, types...), with ctags"),
                ("ctrl+u", "  the selected one's usages, as a # search"),
                ("@", "git lens: changes, commits, branches (experimental)"),
                ("ctrl+d", "  the diff or the file"),
                ("ctrl+s", "  stage/unstage the change"),
            ],
        ),
    ]
}

/// The F1 overview's columns of lines and where it goes in `area`
fn help_layout(area: Rect, options: ViewOptions) -> (Vec<Vec<Line<'static>>>, Rect) {
    let sections = help_sections(options);
    let key_width = sections
        .iter()
        .flat_map(|(_, hints)| hints.iter().map(|(k, _)| k.width()))
        .max()
        .unwrap_or(0);
    // Each section's lines, so they can be stacked in one column or, when
    // that's taller than the screen, split into two side by side
    let blocks: Vec<Vec<Line>> = sections
        .iter()
        .map(|(title, hints)| {
            let mut lines = vec![Line::styled(
                *title,
                Style::new().add_modifier(Modifier::BOLD),
            )];
            lines.extend(hints.iter().map(|(key, label)| {
                Line::from(vec![
                    Span::styled(
                        format!("  {key:<key_width$}  "),
                        Style::new().fg(Color::Blue),
                    ),
                    Span::raw(*label),
                ])
            }));
            lines
        })
        .collect();
    let stack = |blocks: &[Vec<Line<'static>>]| -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for (i, block) in blocks.iter().enumerate() {
            if i > 0 {
                lines.push(Line::default());
            }
            lines.extend(block.iter().cloned());
        }
        lines
    };
    let widest = |lines: &[Line]| lines.iter().map(Line::width).max().unwrap_or(0) as u16;
    let one = stack(&blocks);
    const GAP: u16 = 3;
    let columns = if one.len() as u16 + 2 > area.height && blocks.len() > 1 {
        // The split that makes the taller column shortest
        let heights: Vec<usize> = blocks.iter().map(|b| b.len() + 1).collect();
        let total: usize = heights.iter().sum();
        let split = (1..blocks.len())
            .min_by_key(|&k| {
                let left: usize = heights[..k].iter().sum();
                left.max(total - left)
            })
            .unwrap_or(1);
        let (left, right) = (stack(&blocks[..split]), stack(&blocks[split..]));
        if widest(&left) + GAP + widest(&right) + 4 <= area.width {
            vec![left, right]
        } else {
            // Too narrow for two: one column without the blank lines between
            // sections (the bold titles still separate them)
            vec![blocks.concat()]
        }
    } else {
        vec![one]
    };
    let content_width =
        columns.iter().map(|c| widest(c)).sum::<u16>() + GAP * (columns.len() as u16 - 1);
    let content_height = columns.iter().map(Vec::len).max().unwrap_or(0) as u16;
    // Borders and a column of padding on each side
    let width = (content_width + 4).min(area.width);
    let height = (content_height + 2).min(area.height);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    (columns, rect)
}

/// How far the F1 overview can scroll in `area`: zero when it fits
pub fn help_max_scroll(area: Rect, options: ViewOptions) -> usize {
    let (columns, rect) = help_layout(area, options);
    let content = columns.iter().map(Vec::len).max().unwrap_or(0);
    content.saturating_sub(usize::from(rect.height.saturating_sub(2)))
}

/// The F1 overview, centred over everything; scrolled by
/// `options.help_scroll` when it's taller than the screen
fn draw_help(buf: &mut Buffer, area: Rect, options: ViewOptions) {
    use ratatui::widgets::{Block, Clear, Widget};
    const GAP: u16 = 3;
    let widest = |lines: &[Line]| lines.iter().map(Line::width).max().unwrap_or(0) as u16;
    let (columns, rect) = help_layout(area, options);
    let max_scroll = help_max_scroll(area, options);
    let scroll = options.help_scroll.min(max_scroll);
    let closing = match (scroll > 0, scroll < max_scroll) {
        (false, false) => " any key closes ",
        (false, true) => " \u{2193} more \u{b7} any other key closes ",
        (true, true) => " \u{2191}\u{2193} more \u{b7} any other key closes ",
        (true, false) => " \u{2191} more \u{b7} any other key closes ",
    };
    Clear.render(rect, buf);
    let block = Block::bordered()
        .border_style(Style::new().fg(Color::DarkGray))
        .title(" keys ")
        .title_bottom(Line::from(closing).right_aligned());
    let inner = block.inner(rect);
    block.render(rect, buf);
    let mut x = inner.x + 1;
    let right = inner.x + inner.width;
    for column in &columns {
        let shown = column.iter().skip(scroll).take(usize::from(inner.height));
        for (i, line) in shown.enumerate() {
            buf.set_line(x, inner.y + i as u16, line, right.saturating_sub(x));
        }
        x = x.saturating_add(widest(column) + GAP).min(right);
    }
}

/// Narrower terminals don't get a preview pane
pub const PREVIEW_MIN_WIDTH: u16 = 80;
/// The results' share of the width next to a preview: the golden cut, the
/// larger part for the preview
const LIST_SHARE: f32 = 0.382;
/// Shorter terminals have no hint row
const MIN_HEIGHT_FOR_HINTS: u16 = 4;

/// Where things go on screen. Top down: the prompt (with the status in it),
/// the results, and the key hints as the last row (with at least 4 rows).
/// With the prompt at the bottom the results come first, ending at the
/// prompt; the hints stay last. With a preview, the left part has all that
/// and the preview takes the rest, top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub area: Rect,
    pub prompt_top: bool,
    prompt_y: u16,
    hints_y: Option<u16>,
    /// The row of the best visible match, next to the prompt
    first_item_y: u16,
    list_rows: u16,
    list_width: u16,
    preview: Option<Rect>,
}

impl Layout {
    pub fn new(area: Rect, prompt_top: bool) -> Self {
        Self::with_preview(area, prompt_top, false)
    }

    /// `preview`: whether to show the preview pane, if the terminal is wide
    /// enough for it
    pub fn with_preview(area: Rect, prompt_top: bool, preview: bool) -> Self {
        let has_hints = area.height >= MIN_HEIGHT_FOR_HINTS;
        let hint_rows = u16::from(has_hints);
        let list_rows = area.height.saturating_sub(1 + hint_rows);
        let bottom = area.bottom();
        let hints_y = has_hints.then(|| bottom - 1);
        let (prompt_y, first_item_y) = if prompt_top {
            (area.y, area.y + 1)
        } else {
            let prompt_y = bottom.saturating_sub(1 + hint_rows);
            (prompt_y, prompt_y.saturating_sub(1))
        };

        let show_preview = preview && area.width >= PREVIEW_MIN_WIDTH && list_rows > 0;
        let list_width = if show_preview {
            (f32::from(area.width) * LIST_SHARE).round() as u16
        } else {
            area.width
        };
        let preview = show_preview.then(|| {
            Rect::new(
                area.x + list_width,
                area.y,
                area.width - list_width,
                area.height,
            )
        });
        Self {
            area,
            prompt_top,
            prompt_y,
            hints_y,
            first_item_y,
            list_rows,
            list_width,
            preview,
        }
    }

    /// How many result rows fit
    pub fn list_rows(&self) -> usize {
        usize::from(self.list_rows)
    }

    /// The columns of the results, prompt and key hints
    pub fn list_width(&self) -> u16 {
        self.list_width
    }

    pub fn preview(&self) -> Option<Rect> {
        self.preview
    }

    pub fn prompt_y(&self) -> u16 {
        self.prompt_y
    }

    pub fn hints_y(&self) -> Option<u16> {
        self.hints_y
    }

    /// Screen row of the `k`-th visible result (0 is the first visible one)
    pub fn item_y(&self, k: usize) -> Option<u16> {
        if k >= self.list_rows() {
            return None;
        }
        let k = k as u16;
        Some(if self.prompt_top {
            self.first_item_y + k
        } else {
            self.first_item_y - k
        })
    }

    /// The visible-result position shown on screen row `y`
    pub fn row_at(&self, y: u16) -> Option<usize> {
        if self.list_rows == 0 {
            return None;
        }
        let k = if self.prompt_top {
            y.checked_sub(self.first_item_y)?
        } else {
            self.first_item_y.checked_sub(y)?
        };
        (k < self.list_rows).then_some(usize::from(k))
    }

    /// Whether column `x` is in the results (not the preview)
    pub fn in_list_column(&self, x: u16) -> bool {
        x >= self.area.x && x < self.area.x + self.list_width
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

pub(crate) fn cells_width(cells: &[Cell]) -> usize {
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

pub(crate) fn match_style() -> Style {
    Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)
}

pub(crate) fn description_style(selected: bool) -> Style {
    Style::new().fg(if selected {
        Color::Gray
    } else {
        Color::DarkGray
    })
}

/// The line for one result row, `width` columns wide; the description only
/// with `description`
pub fn item_line(
    item: &Item,
    query: Option<&[u8]>,
    width: u16,
    selected: bool,
    hint: &str,
    is_error: bool,
    description: bool,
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
    if description && !item.description.is_empty() && title_width + GAP + 4 <= avail {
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

/// `cells` cut from the left to `max_width` columns, starting with an
/// ellipsis if it cut: for paths, whose end matters most
pub fn fit_cells_left(cells: Vec<Cell>, max_width: usize) -> Vec<Cell> {
    if cells_width(&cells) <= max_width {
        return cells;
    }
    let budget = max_width.saturating_sub(1);
    let mut used = 0;
    let mut keep = cells.len();
    while keep > 0 {
        let w = cells[keep - 1].0.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        used += w;
        keep -= 1;
    }
    let mut out = Vec::with_capacity(cells.len() - keep + 1);
    if max_width > 0 {
        out.push((ELLIPSIS, false));
    }
    out.extend_from_slice(&cells[keep..]);
    out
}

/// `cells` fitted to `max_width` columns so the first highlighted one stays
/// in view with some context before it: ellipses where it cut
pub fn fit_cells_around_match(cells: Vec<Cell>, max_width: usize) -> Vec<Cell> {
    if cells_width(&cells) <= max_width {
        return cells;
    }
    let first = cells.iter().position(|&(_, hit)| hit).unwrap_or(0);
    // Up to a third of the room goes to what's before the match
    let context = max_width / 3;
    let mut start = first;
    let mut before = 0;
    while start > 0 {
        let w = cells[start - 1].0.width().unwrap_or(0);
        if before + w > context {
            break;
        }
        before += w;
        start -= 1;
    }
    if start == 0 {
        return fit_cells(cells, max_width);
    }
    let mut out = vec![(ELLIPSIS, false)];
    out.extend(fit_cells(
        cells[start..].to_vec(),
        max_width.saturating_sub(1),
    ));
    out
}

/// A content search row, `width` columns wide: per file the path and how
/// many matches, per match the path, line and the line's text with the
/// matches highlighted
pub fn grep_row_line(
    row: &GrepRow,
    width: u16,
    selected: bool,
    hint: &str,
    grouped: bool,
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
    let dim = description_style(selected);
    const GAP: usize = 2;

    let used = if grouped {
        let count = row.hits.len().to_string();
        let room = avail.saturating_sub(count.width() + GAP);
        let path = fit_cells_left(highlight_cells(&row.shown, &[]), room);
        let used = cells_width(&path) + GAP + count.width();
        spans.extend(spans_from_cells(&path, Style::new(), Style::new()));
        spans.push(Span::raw(" ".repeat(GAP)));
        spans.push(Span::styled(count, dim));
        used
    } else {
        let hit = &row.hits[0];
        // Indentation says nothing here; tabs would show as replacement
        // characters (and are one byte, like the space)
        let text = hit.text.replace('\t', " ");
        let indent = text.len() - text.trim_start().len();
        let positions: Vec<usize> = hit
            .ranges
            .iter()
            .flat_map(|&(s, e)| s.max(indent)..e)
            .map(|p| p - indent)
            .collect();
        let text_cells = highlight_cells(&text[indent..], &positions);
        let line_label = format!(":{}", hit.line);
        // The text keeps at least 40% of the room; the path gives way first
        let text_min = cells_width(&text_cells).min(avail * 2 / 5);
        let path_room = avail
            .saturating_sub(text_min + GAP + line_label.width())
            .max(4);
        let path = fit_cells_left(highlight_cells(&row.shown, &[]), path_room);
        let label_width = cells_width(&path) + line_label.width();
        let text_cells =
            fit_cells_around_match(text_cells, avail.saturating_sub(label_width + GAP));
        spans.extend(spans_from_cells(&path, Style::new(), Style::new()));
        spans.push(Span::styled(line_label, dim));
        spans.push(Span::raw(" ".repeat(GAP)));
        spans.extend(spans_from_cells(&text_cells, Style::new(), match_style()));
        label_width + GAP + cells_width(&text_cells)
    };

    if hint_width > 0 {
        let pad = avail.saturating_sub(used) + 1;
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(hint.to_owned(), dim));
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
    if state.dirs_only {
        return format!("Jump to {} directories...", format_file_count(files));
    }
    match state.kinds {
        Kinds::Files => return "Search files only...".to_owned(),
        Kinds::Dirs => return "Search directories only...".to_owned(),
        Kinds::All => {}
    }
    format!(
        "Search {} files... (# contents, : symbols, > utility actions, ! applications)",
        format_file_count(files)
    )
}

/// The status, right-aligned in the prompt row like in the GUI's input:
/// the scan state, and while typing the matches and the page shown. With an
/// empty input the placeholder already says how many files there are.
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
                String::new()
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
            let only = match state.kinds {
                Kinds::All => "",
                Kinds::Files => "files only ",
                Kinds::Dirs => "dirs only ",
            };
            Line::from(vec![
                Span::styled(only, Style::new().fg(Color::Cyan)),
                Span::styled(icon, Style::new().fg(color)),
                Span::styled(text, dim),
            ])
        }
        AppMode::ContextMenu { .. } | AppMode::SourceMenu { .. } => Line::default(),
        AppMode::SourceSearch { source, .. } => {
            let Some(summary) = &state.source_summary else {
                return Line::default();
            };
            let (icon, color) = if summary.running {
                ("\u{27f3}", Color::Yellow)
            } else {
                ("\u{2713}", Color::Green)
            };
            let what = match source {
                Some(title) => title.clone(),
                None if summary.sources == 1 => "1 source".to_owned(),
                None => format!("{} sources", summary.sources),
            };
            let mut text = format!(" {} \u{b7} {what}", state.items.len());
            if summary.skipped > 0 {
                text.push_str(&format!(" \u{b7} {} bad lines", summary.skipped));
            }
            Line::from(vec![
                Span::styled(icon, Style::new().fg(color)),
                Span::styled(text, dim),
            ])
        }
        AppMode::ContentSearch { query } => {
            if query.is_empty() {
                return Line::default();
            }
            let Some(update) = &state.last_grep_update else {
                return Line::styled("\u{27f3}", Style::new().fg(Color::Yellow));
            };
            let (icon, color) = if update.done {
                ("\u{2713}", Color::Green)
            } else {
                ("\u{27f3}", Color::Yellow)
            };
            let more = if update.capped { "+" } else { "" };
            Line::from(vec![
                Span::styled(icon, Style::new().fg(color)),
                Span::styled(format!(" {}{more}", update.matches.len()), dim),
            ])
        }
        AppMode::SymbolSearch { .. } => symbol_status_line(state),
        AppMode::AppSearch { .. } | AppMode::CommandSearch { .. } => {
            Line::styled(format!("{}", state.items.len()), dim)
        }
        AppMode::GitLens { .. } => crate::git_lens::status_line(state),
        AppMode::Error => Line::default(),
    }
}

/// While ctags runs, how many symbols it found so far; then how many match
fn symbol_status_line(state: &State) -> Line<'static> {
    let dim = Style::new().fg(Color::DarkGray);
    let running = Style::new().fg(Color::Yellow);
    let Some(status) = &state.last_symbol_status else {
        return Line::from(vec![
            Span::styled("\u{27f3}", running),
            Span::styled(" indexing symbols\u{2026}", dim),
        ]);
    };
    if status.error.is_some() {
        return Line::styled("\u{2717} ctags", Style::new().fg(Color::Red));
    }
    let total = format_file_count(status.count);
    if !status.done {
        return Line::from(vec![
            Span::styled("\u{27f3}", running),
            Span::styled(format!(" indexing symbols\u{2026} {total}"), dim),
        ]);
    }
    let more = if status.capped { "+" } else { "" };
    Line::from(vec![
        Span::styled("\u{2713}", Style::new().fg(Color::Green)),
        Span::styled(
            format!(
                " {}/{total}{more} symbols",
                format_file_count(state.symbol_matches)
            ),
            dim,
        ),
    ])
}

/// Draws the whole screen. `preview` is the selected file's preview, if
/// it's ready.
pub fn render(frame: &mut Frame, app: &App, options: ViewOptions, preview: Option<&Preview>) {
    let state = app.state();
    let layout = options.layout(frame.area(), state);
    let query = app.highlight_query();
    let cursor = draw(
        frame.buffer_mut(),
        &layout,
        state,
        query.as_deref(),
        options,
        preview,
    );
    if let Some(position) = cursor {
        frame.set_cursor_position(position);
    }
}

/// The preview pane: a separator column, then the content (or a note while
/// it loads)
fn draw_preview(
    buf: &mut Buffer,
    pane: Rect,
    preview: Option<&Preview>,
    scroll: usize,
    hits: &[GrepMatch],
    current_hit: usize,
    view_hints: &[Hint],
) {
    let border = Style::new().fg(Color::DarkGray);
    for y in pane.top()..pane.bottom() {
        buf.set_string(pane.x, y, "\u{2502}", border);
    }
    // One column of padding after the separator
    let x = pane.x + 2;
    let width = pane.width.saturating_sub(2);
    if width == 0 {
        return;
    }
    let loading = [Line::styled(
        "loading\u{2026}",
        Style::new()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::ITALIC),
    )];
    let lines = preview.map_or(&loading[..], |p| &p.lines);
    let rows = preview_rows(pane);
    let scroll = preview.map_or(0, |p| scroll.min(max_preview_scroll(p, pane)));
    // Bottom-up layouts put the start of the file at the top all the same
    // Content search matches: all marked in the gutter, the current one's
    // line highlighted
    let hit_index = |h: &GrepMatch| usize::try_from(h.line.saturating_sub(1)).unwrap_or(usize::MAX);
    let current = hits.get(current_hit).map(hit_index);
    for (i, line) in lines.iter().skip(scroll).take(rows).enumerate() {
        let y = pane.y + i as u16;
        let index = scroll + i;
        if preview.is_some() && current == Some(index) {
            buf.set_style(
                Rect::new(x - 1, y, width + 1, 1),
                Style::new().bg(SELECTED_BG),
            );
        }
        buf.set_line(x, y, line, width);
        if preview.is_some() && hits.iter().any(|h| hit_index(h) == index) {
            buf.set_string(x - 1, y, "\u{25b8}", Style::new().fg(Color::Yellow));
        }
    }

    if rows < usize::from(pane.height) {
        let y = pane.bottom() - 1;
        let position = preview.map(|p| {
            let lines = position_text(p, scroll, rows);
            if hits.len() > 1 {
                format!(
                    "match {}/{}  {lines}",
                    current_hit.min(hits.len() - 1) + 1,
                    hits.len()
                )
            } else {
                lines
            }
        });
        let position_width = position.as_ref().map_or(0, |p| p.width() + 1);
        // From right after the separator: hints_line leads with a space
        let room = usize::from(width + 1).saturating_sub(position_width);
        let hints: Vec<Hint> = std::iter::once(SCROLL_HINT)
            .chain(view_hints.iter().copied())
            .collect();
        buf.set_line(x - 1, y, &hints_line(&hints, room, None), width + 1);
        if let Some(position) = position
            && position_width <= usize::from(width)
        {
            let px = x + width - position.width() as u16;
            buf.set_string(px, y, position, Style::new().fg(Color::DarkGray));
        }
    }
}

/// `41-80/1200`: the lines shown and how many there are. A `+` when the
/// file has more than the preview, an ellipsis while it's still loading.
fn position_text(preview: &Preview, scroll: usize, rows: usize) -> String {
    let total = preview.lines.len();
    let first = (scroll + 1).min(total);
    let last = (scroll + rows).min(total);
    let more = if !preview.complete {
        "\u{2026}"
    } else if preview.truncated {
        "+"
    } else {
        ""
    };
    format!("{first}\u{2013}{last}/{total}{more}")
}

/// Draws into `buf`; returns where the text cursor goes, if it is shown
fn draw(
    buf: &mut Buffer,
    layout: &Layout,
    state: &State,
    query: Option<&[u8]>,
    options: ViewOptions,
    preview: Option<&Preview>,
) -> Option<Position> {
    if layout.area.width == 0 || layout.area.height == 0 {
        return None;
    }
    let list_width = layout.list_width();
    // Everything but the preview goes in the left column
    let area = Rect {
        width: list_width,
        ..layout.area
    };

    // Results, with a tag column if custom source items are among them
    let tags = crate::sources::has_tags(state);
    let tag_width = if tags { crate::sources::TAG_WIDTH } else { 0 };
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
        // File details only on request; apps and commands keep theirs
        let description =
            options.file_details || item.path.is_none() || state.source_row(index).is_some();
        let grep_row = matches!(state.mode, AppMode::ContentSearch { .. })
            .then(|| state.grep_rows.get(index))
            .flatten();
        let symbol_row = matches!(state.mode, AppMode::SymbolSearch { .. })
            .then(|| state.symbol_rows.get(index))
            .flatten();
        let git_row = matches!(state.mode, AppMode::GitLens { .. })
            .then(|| state.git_rows.get(index))
            .flatten();
        let line = if let Some(row) = grep_row {
            grep_row_line(row, list_width, selected, &hint, options.group_matches)
        } else if let Some(row) = symbol_row {
            crate::symbol_view::symbol_row_line(row, query, list_width, selected, &hint)
        } else if let Some(row) = git_row {
            crate::git_lens::row_line(row, query, list_width, selected, &hint)
        } else {
            let mut line = item_line(
                item,
                query,
                list_width.saturating_sub(tag_width),
                selected,
                &hint,
                state.has_errors(),
                description,
            );
            if tags {
                // After the selection marker
                let at = line.spans.len().min(1);
                line.spans.insert(at, crate::sources::tag(state, index));
            }
            line
        };
        let row = Rect::new(area.x, y, list_width, 1);
        if selected {
            buf.set_style(row, Style::new().bg(SELECTED_BG));
        }
        buf.set_line(area.x, y, &line, list_width);
    }

    let hints = key_hints(state, options);
    if let Some(pane) = layout.preview() {
        draw_preview(
            buf,
            pane,
            preview,
            options.preview_scroll,
            &crate::git_lens::preview_hits(state, preview),
            options.preview_hit,
            &hints.view,
        );
    }

    if let Some(y) = layout.hints_y() {
        // The toggles go to the preview's hint row if there is one
        let row: Vec<Hint> = if layout.preview().is_some() {
            hints.actions
        } else {
            hints.actions.into_iter().chain(hints.view).collect()
        };
        let line = hints_line(&row, usize::from(area.width), Some(HELP_HINT));
        buf.set_line(area.x, y, &line, area.width);
    }

    let cursor = draw_prompt_row(buf, area, layout.prompt_y(), state);
    if options.help {
        draw_help(buf, layout.area, options);
        return None;
    }
    cursor
}

/// The prompt, with the status right-aligned in its row if there's room
fn draw_prompt_row(buf: &mut Buffer, area: Rect, y: u16, state: &State) -> Option<Position> {
    let status = status_line(state);
    let status_width = status.width() as u16;
    let reserved = status_width + 2;
    let prompt_area = if status_width > 0 && reserved + MARKER_WIDTH + 8 <= area.width {
        buf.set_line(area.right() - 1 - status_width, y, &status, status_width);
        Rect {
            width: area.width - reserved,
            ..area
        }
    } else {
        area
    };
    draw_prompt(buf, prompt_area, y, state)
}

/// The prompt row within `area`: the input, or what stands in for it
fn draw_prompt(buf: &mut Buffer, area: Rect, y: u16, state: &State) -> Option<Position> {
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
        AppMode::ContextMenu { title, .. } | AppMode::SourceMenu { title, .. } => {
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
        // Bottom up: hints, prompt (with the status in it), then the results
        let l = Layout::new(rect(30, 10), false);
        assert_eq!(l.list_rows(), 8);
        assert_eq!((l.hints_y(), l.prompt_y()), (Some(9), 8));
        assert_eq!(l.item_y(0), Some(7));
        assert_eq!(l.item_y(7), Some(0));
        assert_eq!(l.item_y(8), None);
        for k in 0..8 {
            assert_eq!(l.row_at(l.item_y(k).unwrap()), Some(k));
        }
        for y in 8..=10 {
            assert_eq!(l.row_at(y), None);
        }

        // Top down: prompt, the results, then the hints
        let r = Layout::new(rect(30, 10), true);
        assert_eq!((r.prompt_y(), r.hints_y()), (0, Some(9)));
        assert_eq!(r.item_y(0), Some(1));
        assert_eq!(r.item_y(7), Some(8));
        for k in 0..8 {
            assert_eq!(r.row_at(r.item_y(k).unwrap()), Some(k));
        }
        for y in [0, 9] {
            assert_eq!(r.row_at(y), None);
        }

        // Too short for hints
        let short = Layout::new(rect(30, 3), false);
        assert_eq!((short.hints_y(), short.prompt_y()), (None, 2));
        assert_eq!(short.list_rows(), 2);
        let tiny = Layout::new(rect(30, 1), false);
        assert_eq!((tiny.list_rows(), tiny.prompt_y()), (0, 0));
        assert_eq!(tiny.row_at(0), None);
    }

    #[test]
    fn preview_gets_the_larger_golden_part_top_to_bottom() {
        let l = Layout::with_preview(rect(100, 10), false, true);
        assert_eq!(l.list_width(), 38);
        assert_eq!(l.preview(), Some(Rect::new(38, 0, 62, 10)));
        assert!(l.in_list_column(37) && !l.in_list_column(38));
        let r = Layout::with_preview(rect(120, 10), true, true);
        assert_eq!(r.list_width(), 46);
        assert_eq!(r.preview(), Some(Rect::new(46, 0, 74, 10)));
        // Its hint row is the screen's
        assert_eq!(preview_rows(r.preview().unwrap()), 9);
        // Too narrow, or turned off
        let narrow = Layout::with_preview(rect(PREVIEW_MIN_WIDTH - 1, 10), false, true);
        assert_eq!(
            (narrow.preview(), narrow.list_width()),
            (None, PREVIEW_MIN_WIDTH - 1)
        );
        assert_eq!(Layout::new(rect(80, 10), false).preview(), None);
    }

    #[test]
    fn hints_split_into_actions_and_view() {
        let state = State::new(vec![], false);
        let view = [
            ("ctrl+p", "preview"),
            ("ctrl+r", "paths"),
            ("ctrl+l", "details"),
            ("ctrl+t", "files/dirs"),
        ];
        // The same labels whatever the toggles are at
        for options in [
            OPTS,
            ViewOptions {
                preview: true,
                relative_paths: true,
                file_details: true,
                ..OPTS
            },
        ] {
            assert_eq!(key_hints(&state, options).view, view);
        }
        // Nothing to toggle when only directories are indexed
        let dirs_only = State {
            dirs_only: true,
            ..state.clone()
        };
        assert_eq!(key_hints(&dirs_only, OPTS).view, view[..3]);
        let emit = ViewOptions { emit: true, ..OPTS };
        assert_eq!(
            key_hints(&state, emit).actions,
            [
                ("\u{23ce}", "insert"),
                ("alt+\u{23ce}", "cd"),
                ("ctrl+e", "edit"),
                ("tab", "actions")
            ]
        );
    }

    #[test]
    fn hints_drop_whole_entries_but_keep_the_pinned_one() {
        let hints = [("Enter", "open"), ("Tab", "actions"), ("Esc", "quit")];
        let text = |w, pinned| {
            let line = hints_line(&hints, w, pinned);
            line.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert_eq!(text(80, None), " Enter open  Tab actions  Esc quit");
        assert_eq!(text(30, None), " Enter open  Tab actions");
        assert_eq!(text(5, None), " ");
        assert_eq!(
            text(80, Some(HELP_HINT)),
            " Enter open  Tab actions  Esc quit  f1 keys"
        );
        // Others make room for it
        assert_eq!(
            text(34, Some(HELP_HINT)),
            " Enter open  Tab actions  f1 keys"
        );
        assert_eq!(text(8, Some(HELP_HINT)), " f1 keys");
        // One dim colour, like agentdeck
        let line = hints_line(&hints, 80, None);
        assert_eq!(line.style.fg, Some(Color::DarkGray));
    }

    #[test]
    fn help_overlay_lists_every_key() {
        let fx = fixture(&[], vec![]);
        let opts = ViewOptions {
            help: true,
            emit: true,
            ..OPTS
        };
        let (rows, cursor) = screen(&fx.app, 80, 30, opts);
        let all = rows.join("\n");
        // At 80x30 it doesn't fit: the rest is a scroll away
        let max = help_max_scroll(Rect::new(0, 0, 80, 30), opts);
        let (scrolled, _) = screen(
            &fx.app,
            80,
            30,
            ViewOptions {
                help_scroll: max,
                ..opts
            },
        );
        let all_of_it = format!("{all}\n{}", scrolled.join("\n"));
        for key in [
            "alt+\u{23ce}",
            "ctrl+e",
            "ctrl+p",
            "ctrl+r",
            "ctrl+l",
            "pgup/pgdn",
            "ctrl+1..0",
            "esc, ctrl+c",
            "ctrl+x",
            "ctrl+s",
        ] {
            assert!(all_of_it.contains(key), "{key} missing:\n{all_of_it}");
        }
        if max > 0 {
            assert!(all.contains("\u{2193} more"), "{all}");
            assert!(
                scrolled.join("\n").contains("\u{2191} more"),
                "{scrolled:?}"
            );
        }
        // Wide and tall enough: all of it at once
        assert_eq!(help_max_scroll(Rect::new(0, 0, 160, 50), opts), 0);
        assert!(
            all.contains(" keys ") && all.contains("key closes"),
            "{all}"
        );
        // No text cursor while it's open
        assert_eq!(cursor, None);
        // Not without it
        let (rows, _) = screen(&fx.app, 80, 30, ViewOptions { emit: true, ..OPTS });
        assert!(!rows.join("\n").contains("any key closes"));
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
        screen_with_preview(app, w, h, options, None)
    }

    fn screen_with_preview(
        app: &App,
        w: u16,
        h: u16,
        options: ViewOptions,
        preview: Option<&Preview>,
    ) -> (Vec<String>, Option<Position>, Buffer) {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render(f, app, options, preview)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        // `render` only places the cursor; ask `draw` where it goes
        let area = Rect::new(0, 0, w, h);
        let query = app.highlight_query();
        let cursor = draw(
            &mut Buffer::empty(area),
            &options.layout(area, app.state()),
            app.state(),
            query.as_deref(),
            options,
            preview,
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
        prompt_top: false,
        ctrl_digit_hints: true,
        emit: false,
        preview: false,
        preview_scroll: 0,
        relative_paths: false,
        file_details: false,
        help: false,
        help_scroll: 0,
        preview_hit: 0,
        group_matches: false,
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
        // key hints under the prompt
        assert_eq!(
            rows[7],
            " \u{23ce} open  tab actions  ctrl+p preview  ctrl+r paths  ctrl+l details  f1 keys"
        );
        assert!(rows[6].starts_with("> alph"), "{rows:?}");
        assert_eq!(cursor, Some(Position::new(6, 6)));
        // status right-aligned in the prompt row: scan complete, matches/files
        assert!(
            rows[6].ends_with(&format!("\u{2713} {total_matches}/4")),
            "{rows:?}"
        );
        // best match nearest the prompt, selected with a marker and a hint;
        // no file details by default
        assert!(rows[5].starts_with("> "), "{rows:?}");
        assert!(rows[5].contains("alpha"), "{rows:?}");
        assert!(rows[5].ends_with("Ctrl+1"), "{rows:?}");
        assert!(!rows[5].contains("rw"), "{rows:?}");
        assert!(rows[4].starts_with("  "), "{rows:?}");
        assert!(rows[4].ends_with("Ctrl+2"), "{rows:?}");
        assert!(rows[0].is_empty());

        // Ctrl+L shows them
        let details = ViewOptions {
            file_details: true,
            ..OPTS
        };
        let (rows, _) = screen(&fx.app, 100, 8, details);
        assert!(rows[5].contains("rw"), "{rows:?}");
        assert!(rows[7].contains("ctrl+l details"), "{rows:?}");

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
    fn default_layout_puts_prompt_on_top_and_hints_last() {
        let mut fx = fixture(&["alpha.txt"], vec![]);
        settle(&mut fx.app, |s| s.last_file_update.is_some());
        type_text(&mut fx.app, "alpha");
        settle(&mut fx.app, |s| {
            s.items
                .first()
                .is_some_and(|i| i.title.contains("alpha.txt"))
        });
        let opts = ViewOptions {
            prompt_top: true,
            ctrl_digit_hints: false,
            emit: false,
            preview: false,
            preview_scroll: 0,
            relative_paths: false,
            file_details: false,
            help: false,
            help_scroll: 0,
            preview_hit: 0,
            group_matches: false,
        };
        let (rows, cursor) = screen(&fx.app, 80, 6, opts);
        assert!(rows[0].starts_with("> alpha"), "{rows:?}");
        assert!(rows[0].ends_with("\u{2713} 1/1"), "{rows:?}");
        assert_eq!(cursor, Some(Position::new(7, 0)));
        assert!(
            rows[1].starts_with("> ") && rows[1].contains("alpha.txt"),
            "{rows:?}"
        );
        assert!(!rows[1].contains("Ctrl+"), "{rows:?}");
        assert!(rows[5].starts_with(" \u{23ce} open"), "{rows:?}");
    }

    #[test]
    fn empty_input_shows_placeholder_and_cursor_at_start() {
        let fx = fixture(&[], vec![]);
        let (rows, cursor) = screen(&fx.app, 90, 5, OPTS);
        assert!(rows[3].starts_with("> Search 0 files..."), "{rows:?}");
        assert_eq!(cursor, Some(Position::new(2, 3)));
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
        assert_eq!(rows[4], " \u{23ce} run  f1 keys");
        assert!(rows[3].starts_with("> !frob"), "{rows:?}");
        // App descriptions stay
        assert!(rows[2].contains("Frobnicator  Frobs things"), "{rows:?}");
        assert!(rows[2].ends_with("Ctrl+1"), "{rows:?}");
        assert!(rows[3].ends_with(" 1"), "{rows:?}");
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
        assert!(rows[3].starts_with("Encountered 1 error(s)"), "{rows:?}");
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
            rows[12].contains("note.txt") && rows[12].contains("Actions"),
            "{rows:?}"
        );
        assert!(rows[13].contains("\u{2190} back"), "{rows:?}");
        assert_eq!(cursor, None);
        // action items with their own hotkeys show them
        assert!(rows.iter().any(|r| r.contains("Remove File")), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("Ctrl+")), "{rows:?}");
    }

    #[test]
    fn preview_pane_beside_the_results() {
        let mut fx = fixture(&["alpha.txt"], vec![]);
        settle(&mut fx.app, |s| s.last_file_update.is_some());
        type_text(&mut fx.app, "alpha");
        settle(&mut fx.app, |s| s.items.len() == 1);
        let path = fx.app.state().items[0].path.clone().unwrap();
        let opts = ViewOptions {
            preview: true,
            ..OPTS
        };
        let preview = Preview {
            path,
            lines: vec![Line::raw("first line"), Line::raw("second line")],
            complete: true,
            truncated: false,
        };
        let (rows, _, buffer) = screen_with_preview(&fx.app, 80, 8, opts, Some(&preview));
        // The results get 31 of 80 columns, the preview the rest, separator
        // first, top to bottom
        assert!(
            (0..8).all(|y| buffer[(31, y)].symbol() == "\u{2502}"),
            "{rows:?}"
        );
        assert!(rows[0].ends_with("\u{2502} first line"), "{rows:?}");
        assert!(rows[1].ends_with("\u{2502} second line"), "{rows:?}");
        assert!(
            rows[5].starts_with("> ") && rows[5].contains("Ctrl+1"),
            "{rows:?}"
        );
        // The prompt and its status stay left of the separator
        assert!(
            rows[6].starts_with("> alpha") && rows[6].contains("1/1 \u{2502}"),
            "{rows:?}"
        );
        // The pane's hint row is next to the main hints
        assert!(rows[7].starts_with(" \u{23ce} open"), "{rows:?}");
        assert!(
            rows[7].contains("\u{2502} \u{21e7}\u{2191}\u{2193} scroll  ctrl+p preview"),
            "{rows:?}"
        );

        // Not ready yet
        let (rows, _, _) = screen_with_preview(&fx.app, 80, 8, opts, None);
        assert!(rows[0].ends_with("loading\u{2026}"), "{rows:?}");
        // Turned off
        let (rows, _, _) = screen_with_preview(&fx.app, 80, 8, OPTS, Some(&preview));
        assert!(!rows.iter().any(|r| r.contains("first line")), "{rows:?}");
    }

    #[test]
    fn preview_scrolls_with_hints_and_position() {
        let mut fx = fixture(&["alpha.txt"], vec![]);
        settle(&mut fx.app, |s| s.last_file_update.is_some());
        type_text(&mut fx.app, "alpha");
        settle(&mut fx.app, |s| s.items.len() == 1);
        let preview = Preview {
            path: fx.app.state().items[0].path.clone().unwrap(),
            lines: (1..=20).map(|i| Line::raw(format!("line {i}"))).collect(),
            complete: true,
            truncated: false,
        };
        let screen_at = |scroll| {
            let opts = ViewOptions {
                preview: true,
                preview_scroll: scroll,
                ..OPTS
            };
            screen_with_preview(&fx.app, 100, 10, opts, Some(&preview)).0
        };
        // 10 rows: 9 preview lines, then the hint row shared with the list
        let rows = screen_at(0);
        assert!(rows[0].ends_with("\u{2502} line 1"), "{rows:?}");
        assert!(rows[8].ends_with("\u{2502} line 9"), "{rows:?}");
        assert!(
            rows[9]
                .contains("\u{2502} \u{21e7}\u{2191}\u{2193} scroll  ctrl+p preview  ctrl+r paths"),
            "{rows:?}"
        );
        assert!(rows[9].ends_with("1\u{2013}9/20"), "{rows:?}");

        let rows = screen_at(5);
        assert!(
            rows[0].ends_with("line 6") && rows[9].ends_with("6\u{2013}14/20"),
            "{rows:?}"
        );
        // Past the end: clamped to the last screenful
        let rows = screen_at(99);
        assert!(
            rows[8].ends_with("line 20") && rows[9].ends_with("12\u{2013}20/20"),
            "{rows:?}"
        );
        let pane = Layout::with_preview(rect(100, 10), false, true)
            .preview()
            .unwrap();
        assert_eq!(
            (preview_rows(pane), max_preview_scroll(&preview, pane)),
            (9, 11)
        );
    }

    #[test]
    fn content_search_status_and_marked_line() {
        use khala_core::grep::{GrepMatch, GrepUpdate};
        let mut state = State::new(vec![], false);
        state.mode = AppMode::ContentSearch { query: "x".into() };
        let text = |l: Line| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert_eq!(text(status_line(&state)), "\u{27f3}");
        let m = GrepMatch {
            path: "/a".into(),
            line: 1,
            text: "x".into(),
            ranges: vec![],
        };
        state.last_grep_update = Some(GrepUpdate {
            query: "x".into(),
            matches: vec![m; 3],
            done: true,
            capped: true,
            error: None,
        });
        assert_eq!(text(status_line(&state)), "\u{2713} 3+");

        // The match's line is marked in the preview
        let preview = Preview {
            path: "/a".into(),
            lines: (1..=20).map(|i| Line::raw(format!("line {i}"))).collect(),
            complete: true,
            truncated: false,
        };
        let hit = |line| GrepMatch {
            path: "/a".into(),
            line,
            text: String::new(),
            ranges: vec![],
        };
        let hits = [hit(3), hit(5)];
        let pane = Rect::new(0, 0, 40, 6);
        let mut buf = Buffer::empty(pane);
        draw_preview(&mut buf, pane, Some(&preview), 1, &hits, 0, &[]);
        // Scrolled by one: line 3 is on the second row, the current match,
        // highlighted; both matches marked in the gutter
        assert_eq!(buf[(2, 1)].symbol(), "l");
        assert_eq!(buf[(5, 1)].bg, SELECTED_BG);
        assert_ne!(buf[(5, 3)].bg, SELECTED_BG);
        assert_eq!(buf[(1, 1)].symbol(), "\u{25b8}");
        assert_eq!(buf[(1, 3)].symbol(), "\u{25b8}");
        assert_eq!(buf[(1, 2)].symbol(), " ");
        let hint_row: String = (0..40).map(|x| buf[(x, 5)].symbol().to_owned()).collect();
        assert!(
            hint_row.trim_end().ends_with("match 1/2  2\u{2013}6/20"),
            "{hint_row}"
        );
    }

    fn text(cells: &[Cell]) -> String {
        cells.iter().map(|c| c.0).collect()
    }

    #[test]
    fn paths_are_cut_from_the_left() {
        let cells = highlight_cells("src/deep/main.rs", &[]);
        assert_eq!(text(&fit_cells_left(cells.clone(), 16)), "src/deep/main.rs");
        assert_eq!(text(&fit_cells_left(cells, 9)), "\u{2026}/main.rs");
    }

    #[test]
    fn long_lines_keep_the_match_in_view() {
        let line = format!("{}needle{}", "a".repeat(40), "b".repeat(40));
        let cells = highlight_cells(&line, &(40..46).collect::<Vec<_>>());
        let fitted = fit_cells_around_match(cells, 30);
        let shown = text(&fitted);
        assert_eq!(cells_width(&fitted), 30);
        // Context before it (a third of the room), ellipses where it cut
        assert!(shown.starts_with("\u{2026}aaaaaaaaaaneedle"), "{shown}");
        assert!(shown.ends_with('\u{2026}'), "{shown}");
        // A match near the start isn't cut before
        let early = highlight_cells(&format!("needle{}", "b".repeat(60)), &[0, 1]);
        assert!(text(&fit_cells_around_match(early, 20)).starts_with("needle"));
    }

    #[test]
    fn grep_rows_per_match_and_per_file() {
        let hit = |line, text: &str, ranges| GrepMatch {
            path: "/r/src/main.rs".into(),
            line,
            text: text.into(),
            ranges,
        };
        let row = GrepRow {
            path: "/r/src/main.rs".into(),
            shown: "src/main.rs".into(),
            hits: vec![
                hit(42, "\tlet needle = 1;", vec![(5, 11)]),
                hit(50, "needle", vec![(0, 6)]),
            ],
        };
        let text_of = |l: Line| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        // Per match: path, line, the text without its indentation, the
        // match highlighted
        let one = GrepRow {
            hits: row.hits[..1].to_vec(),
            ..row.clone()
        };
        let line = grep_row_line(&one, 60, false, "", false);
        assert_eq!(
            text_of(line.clone()).trim_end(),
            "  src/main.rs:42  let needle = 1;"
        );
        let hl = line
            .spans
            .iter()
            .find(|s| s.style.fg == Some(Color::Green))
            .unwrap();
        assert_eq!(hl.content, "needle");
        // Per file: the path and how many matches
        let line = grep_row_line(&row, 60, true, "Ctrl+1", true);
        let shown = text_of(line);
        assert!(shown.starts_with("> src/main.rs  2"), "{shown}");
        assert!(shown.ends_with("Ctrl+1"), "{shown}");
        // Narrow: the path gives way, the match stays
        let long = GrepRow {
            shown: "a/very/long/directory/structure/src/main.rs".into(),
            ..one
        };
        let shown = text_of(grep_row_line(&long, 40, false, "", false));
        assert!(
            shown.contains("\u{2026}") && shown.contains("needle"),
            "{shown}"
        );
        assert!(shown.width() <= 40, "{shown}");
    }

    #[test]
    fn position_marks_loading_and_truncated() {
        let mut p = Preview {
            path: "x".into(),
            lines: vec![Line::raw("a"); 3],
            complete: false,
            truncated: false,
        };
        assert_eq!(position_text(&p, 0, 10), "1\u{2013}3/3\u{2026}");
        p.complete = true;
        p.truncated = true;
        assert_eq!(position_text(&p, 1, 1), "2\u{2013}2/3+");
        p.lines.clear();
        assert_eq!(position_text(&p, 0, 5), "0\u{2013}0/0+");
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
        let line = item_line(&item, None, 30, false, "Ctrl+1", false, true);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text.width(), 30);
        assert!(text.ends_with("Ctrl+1"));
        assert!(text.contains('\u{2026}'));
        assert!(!text.contains("desc"));
    }

    #[cfg(unix)]
    #[test]
    fn source_items_get_a_tag_and_a_preview() {
        let dir = tempfile::tempdir().unwrap();
        let def = khala_core::sources::parse_source(
            "ssh",
            "title=ssh\naction=ssh \"$ID\"\n\
             list_cmd=printf '%s\\n' '{\"title\":\"staging-db\",\"description\":\"10.0.4.12\"}'\n",
            "sh",
            &mut Vec::new(),
        )
        .unwrap();
        let config = Config {
            index_roots: [dir.path().to_path_buf()].into(),
            sources: vec![def],
            ..Config::default()
        };
        let mut app = App::new(
            config,
            AppOptions {
                history_path: Some(dir.path().join("history.txt")),
                desktop_apps: Some(vec![]),
                sources_cache_dir: Some(dir.path().join("cache")),
                ..AppOptions::default()
            },
            Arc::new(|| {}),
        );
        type_text(&mut app, ";stag");
        settle(&mut app, |s| {
            s.items.len() == 1 && !s.source_summary.as_ref().unwrap().running
        });
        let row = crate::sources::preview_row(app.state()).unwrap();
        let preview = crate::sources::details(row);
        let opts = ViewOptions {
            preview: true,
            ..OPTS
        };
        let (rows, _, _) = screen_with_preview(&app, 100, 12, opts, Some(&preview));
        // Bottom-up: the row is right above the prompt with the status
        assert!(rows[10].contains("\u{2713} 1 \u{b7} 1 source"), "{rows:?}");
        assert!(
            rows[9].starts_with("> ssh   staging-db  10.0.4.12"),
            "{rows:?}"
        );
        assert!(rows[0].contains("ssh \u{b7} staging-db"), "{rows:?}");
        assert!(
            rows.iter().any(|r| r.contains("\u{23ce}  ssh staging-db")),
            "{rows:?}"
        );
        assert!(rows[11].contains("\u{23ce} run  tab actions"), "{rows:?}");
    }
}
