//! The git lens in the terminal (`@`, experimental): its rows, previews
//! (a change's diff, a commit, a branch's log), key hints and picks.
//!
//! The lens is for finding and jumping, not a git client: Enter on a change
//! is the usual file pick, Ctrl+E edits it at the current hunk, a commit
//! gives its hash, a branch `git switch <branch>` (with `--emit`, else its
//! name to the clipboard). Ctrl+S (un)stages a change, and that's all it
//! changes. Everything lives here (and in `khala_app::git`,
//! `khala_core::git`) with small hooks elsewhere, so it's easy to remove.

use crate::emit::{Pick, ctrl_digit_index, shell_quote};
use crate::preview::{MAX_LINES, Preview, Target, clean};
use crate::view::{
    Cell, Hint, fit_cells, fit_cells_left, highlight_cells, selected_hits, spans_from_cells,
};
use khala_app::git::{GitRow, row_text};
use khala_app::{AppMode, Input, MouseButton, State};
use khala_core::git::{self, Change, short_age};
use khala_core::grep::GrepMatch;
use khala_core::highlight::match_positions;
use khala_core::keys::{Key, KeyCombo, Modifiers};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use unicode_width::UnicodeWidthStr;

const SELECTED_BG: Color = Color::Indexed(238);
/// Commits a branch preview lists
const BRANCH_LOG: usize = 200;

/// A git preview: what of which refresh (a newer refresh previews anew)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitTarget {
    pub root: PathBuf,
    pub generation: u64,
    pub kind: GitPreview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitPreview {
    /// Its staged and unstaged diffs
    Diff(Change),
    /// `git show` of this hash
    Commit(String),
    /// The log of this branch
    Branch(String),
}

fn in_lens(state: &State) -> bool {
    matches!(state.mode, AppMode::GitLens { .. })
}

fn selected_row(state: &State) -> Option<&GitRow> {
    in_lens(state)
        .then(|| state.git_rows.get(state.selected))
        .flatten()
}

/// What to preview for the selected row. An untracked file, or any change
/// with `show_file` (Ctrl+D), shows the file itself.
pub fn preview_target(state: &State, show_file: bool) -> Option<Target> {
    let generation = state.last_git_update.as_ref()?.generation;
    let git = |root: &Path, kind| {
        Target::Git(GitTarget {
            root: root.to_path_buf(),
            generation,
            kind,
        })
    };
    Some(match selected_row(state)? {
        GitRow::Header(..) => return None,
        GitRow::Change { root, change } if show_file || change.is_untracked() => {
            Target::File(root.join(&change.rel))
        }
        GitRow::Change { root, change } => git(root, GitPreview::Diff(change.clone())),
        GitRow::Commit { root, commit } => git(root, GitPreview::Commit(commit.hash.clone())),
        GitRow::Branch { root, branch } => git(root, GitPreview::Branch(branch.name.clone())),
    })
}

/// Whether the selected row has a preview (for the layout)
pub fn has_preview(state: &State) -> bool {
    selected_row(state).is_some_and(|row| !row.is_header())
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn note(text: impl Into<String>) -> Line<'static> {
    Line::styled(text.into(), dim().add_modifier(Modifier::ITALIC))
}

/// Builds a git preview (runs git: on the preview worker)
pub fn build(target: &GitTarget) -> (Vec<Line<'static>>, bool) {
    let program = Path::new("git");
    let root = &target.root;
    let mut lines = Vec::new();
    let mut truncated = false;
    match &target.kind {
        GitPreview::Diff(change) => {
            let parts = [(true, change.is_staged()), (false, change.is_unstaged())];
            let both = parts.iter().all(|&(_, has)| has);
            for (staged, _) in parts.into_iter().filter(|&(_, has)| has) {
                if both {
                    if !lines.is_empty() {
                        lines.push(Line::default());
                    }
                    let title = if staged { "staged" } else { "unstaged" };
                    lines.push(Line::styled(
                        format!("\u{2500}\u{2500} {title}"),
                        dim().add_modifier(Modifier::BOLD),
                    ));
                }
                match git::diff(program, root, change, staged) {
                    Ok((text, cut)) => {
                        truncated |= cut;
                        if text.trim().is_empty() {
                            lines.push(note("no differences"));
                        }
                        truncated |= diff_lines(&text, &mut lines);
                    }
                    Err(e) => lines.push(note(e)),
                }
            }
        }
        GitPreview::Commit(hash) => match git::show(program, root, hash) {
            Ok((text, cut)) => truncated = diff_lines(&text, &mut lines) || cut,
            Err(e) => lines.push(note(e)),
        },
        GitPreview::Branch(name) => match git::branch_log(program, root, name, BRANCH_LOG) {
            Ok(commits) => {
                let now = unix_now();
                lines.extend(commits.iter().map(|c| {
                    Line::from(vec![
                        Span::styled(c.short.clone(), Style::new().fg(Color::Yellow)),
                        Span::styled(format!(" {:>4}  ", short_age(now - c.time)), dim()),
                        Span::raw(clean(&c.subject)),
                        Span::styled(format!("  {}", clean(&c.author)), dim()),
                    ])
                }));
                truncated = commits.len() >= BRANCH_LOG;
            }
            Err(e) => lines.push(note(e)),
        },
    }
    if lines.is_empty() {
        lines.push(note("nothing to show"));
    }
    (lines, truncated)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Appends `text` (unified diff, or `git show`) coloured line by line:
/// additions green, removals red, hunk headers cyan. Returns whether it
/// stopped at [`MAX_LINES`].
pub fn diff_lines(text: &str, lines: &mut Vec<Line<'static>>) -> bool {
    for raw in text.lines() {
        if lines.len() >= MAX_LINES {
            return true;
        }
        lines.push(Line::styled(clean(raw), diff_style(raw)));
    }
    false
}

fn diff_style(line: &str) -> Style {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    if line.starts_with("+++ ") || line.starts_with("--- ") || line.starts_with("diff ") {
        bold
    } else if line.starts_with("@@") {
        Style::new().fg(Color::Cyan)
    } else if line.starts_with('+') {
        Style::new().fg(Color::Green)
    } else if line.starts_with('-') {
        Style::new().fg(Color::Red)
    } else if line.starts_with("commit ") {
        bold.fg(Color::Yellow)
    } else if [
        "index ",
        "new file",
        "deleted file",
        "similarity",
        "rename ",
        "old mode",
        "new mode",
    ]
    .iter()
    .any(|p| line.starts_with(p))
    {
        dim()
    } else {
        Style::new()
    }
}

/// A hunk of a diff preview: its header's line in the preview, and the
/// line of the new file its first change is at
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hunk {
    pub index: usize,
    pub file_line: Option<u64>,
}

fn line_text(line: &Line) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// The hunks of a diff preview, found by their `@@ -a,b +c,d @@` headers
pub fn hunks(preview: &Preview) -> Vec<Hunk> {
    let texts: Vec<String> = preview.lines.iter().map(line_text).collect();
    texts
        .iter()
        .enumerate()
        .filter(|(_, t)| t.starts_with("@@ "))
        .map(|(index, header)| {
            let start = header
                .split(' ')
                .find_map(|f| f.strip_prefix('+'))
                .and_then(|f| f.split(',').next()?.parse::<u64>().ok());
            // Context lines before the first change
            let context = texts[index + 1..]
                .iter()
                .take_while(|t| t.starts_with(' '))
                .count() as u64;
            Hunk {
                index,
                file_line: start.map(|s| s.max(1) + context),
            }
        })
        .collect()
}

/// The marks the preview steps through with Alt+Up/Down: a content search
/// row's matches, or in the lens a diff's hunks (as matches on the hunk
/// headers' lines)
pub fn preview_hits<'a>(state: &'a State, preview: Option<&Preview>) -> Cow<'a, [GrepMatch]> {
    if !in_lens(state) {
        return Cow::Borrowed(selected_hits(state));
    }
    let Some(preview) = preview else {
        return Cow::Borrowed(&[]);
    };
    Cow::Owned(
        hunks(preview)
            .into_iter()
            .map(|h| GrepMatch {
                path: preview.path.clone(),
                line: h.index as u64 + 1,
                text: String::new(),
                ranges: Vec::new(),
            })
            .collect(),
    )
}

/// The line to edit the selected change at: the `current` hunk's
pub fn edit_line(preview: Option<&Preview>, current: usize) -> Option<u64> {
    let hunks = hunks(preview?);
    hunks.get(current).or(hunks.first())?.file_line
}

/// The pick an input makes in emit/print mode, in the lens
pub fn pick_for(input: &Input, state: &State) -> Option<Pick> {
    let (index, combo) = match *input {
        Input::Key(combo) => match ctrl_digit_index(combo) {
            Some(visible) => (state.visible_offset + visible, None),
            None => (state.selected, Some(combo)),
        },
        Input::ClickItem {
            index,
            button: MouseButton::Primary,
        } => (index, None),
        _ => return None,
    };
    let enter = KeyCombo::new(Key::Enter, Modifiers::NONE);
    // Ctrl+digit and clicks pick like Enter
    let combo = combo.unwrap_or(enter);
    match state.git_rows.get(index)? {
        GitRow::Header(..) => None,
        GitRow::Change { root, change } => {
            let path = root.join(&change.rel);
            if combo == enter {
                Some(Pick::Insert(path))
            } else if combo == KeyCombo::new(Key::Enter, Modifiers::ALT) {
                Some(Pick::Cd(path))
            } else if combo == KeyCombo::new(Key::Letter('e'), Modifiers::CTRL) {
                Some(Pick::Edit(path, None))
            } else {
                None
            }
        }
        GitRow::Commit { commit, .. } => (combo == enter).then(|| Pick::Text(commit.short.clone())),
        GitRow::Branch { branch, .. } => (combo == enter)
            .then(|| Pick::Command(format!("git switch {}", shell_quote(&branch.name)))),
    }
}

/// The key hints for the selected row
pub fn key_hints(state: &State, emit: bool) -> (Vec<Hint>, Vec<Hint>) {
    let view = vec![
        ("alt+\u{2191}\u{2193}", "hunks"),
        ("ctrl+d", "diff/file"),
        ("ctrl+p", "preview"),
    ];
    let actions = match selected_row(state) {
        Some(GitRow::Change { .. }) if emit => vec![
            ("\u{23ce}", "insert"),
            ("ctrl+e", "edit at hunk"),
            ("ctrl+s", "stage/unstage"),
            ("alt+\u{23ce}", "cd"),
        ],
        Some(GitRow::Change { .. }) => vec![("\u{23ce}", "open"), ("ctrl+s", "stage/unstage")],
        Some(GitRow::Commit { .. }) if emit => vec![("\u{23ce}", "insert hash")],
        Some(GitRow::Commit { .. }) => vec![("\u{23ce}", "copy hash")],
        Some(GitRow::Branch { .. }) if emit => vec![("\u{23ce}", "git switch")],
        Some(GitRow::Branch { .. }) => vec![("\u{23ce}", "copy name")],
        _ => vec![],
    };
    (actions, view)
}

/// `main ↑1 · 6 changed`, or a spinner before the first refresh
pub fn status_line(state: &State) -> Line<'static> {
    let Some(update) = &state.last_git_update else {
        return Line::styled("\u{27f3}", Style::new().fg(Color::Yellow));
    };
    let Ok(snapshot) = &update.result else {
        return Line::default();
    };
    // The branch, not the repository's name: it's what tells worktrees
    // apart, and the prompt row has little room next to a preview
    let mut parts = Vec::new();
    let mut head = snapshot
        .head
        .branch
        .clone()
        .unwrap_or_else(|| "detached".to_owned());
    if let Some((ahead, behind)) = snapshot.head.ahead_behind {
        if ahead > 0 {
            head.push_str(&format!(" \u{2191}{ahead}"));
        }
        if behind > 0 {
            head.push_str(&format!(" \u{2193}{behind}"));
        }
    }
    parts.push(head);
    let more = if snapshot.changes_capped { "+" } else { "" };
    parts.push(format!("{}{more} changed", snapshot.changes.len()));
    Line::styled(parts.join(" \u{b7} "), dim())
}

fn status_color(label: &str) -> Color {
    match label.chars().next() {
        Some('A' | '?') => Color::Green,
        Some('D') => Color::Red,
        Some('R' | 'C') => Color::Cyan,
        Some('U') => Color::Magenta,
        _ => Color::Yellow,
    }
}

/// One lens row, `width` columns wide: a section header, a change (status,
/// path, line counts), a commit (hash, subject, age) or a branch (name,
/// age). `hint` is the Ctrl+digit hint, if any.
pub fn row_line(
    row: &GitRow,
    query: Option<&[u8]>,
    width: u16,
    selected: bool,
    hint: &str,
) -> Line<'static> {
    let width = usize::from(width);
    if let GitRow::Header(section, n) = row {
        return Line::from(vec![
            Span::raw("  "),
            Span::styled(section.title(), dim().add_modifier(Modifier::BOLD)),
            Span::styled(format!(" {n}"), dim()),
        ]);
    }
    let marker = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
    let mut spans = vec![if selected {
        Span::styled("> ", marker)
    } else {
        Span::raw("  ")
    }];
    let text = row_text(row);
    let positions = query
        .map(|q| match_positions(text.as_bytes(), q))
        .unwrap_or_default();
    let cells = highlight_cells(&text, &positions);
    let highlight = Style::new().fg(Color::Green).add_modifier(Modifier::BOLD);
    let side_style = Style::new().fg(if selected {
        Color::Gray
    } else {
        Color::DarkGray
    });

    // What's right-aligned: counts or age, then the hint
    let mut right: Vec<Span<'static>> = Vec::new();
    let now = unix_now();
    let (prefix, body): (Vec<Span<'static>>, Vec<Span<'static>>);
    let mut avail = width.saturating_sub(2);
    match row {
        GitRow::Change { change, .. } => {
            if let Some(a) = change.added.filter(|&n| n > 0) {
                right.push(Span::styled(format!("+{a}"), Style::new().fg(Color::Green)));
            }
            if let Some(r) = change.removed.filter(|&n| n > 0) {
                if !right.is_empty() {
                    right.push(Span::raw(" "));
                }
                right.push(Span::styled(
                    format!("\u{2212}{r}"),
                    Style::new().fg(Color::Red),
                ));
            }
            let label = change.label();
            let label = format!("{label:<2} ");
            avail = avail.saturating_sub(label.width());
            prefix = vec![Span::styled(
                label.clone(),
                Style::new()
                    .fg(status_color(&label))
                    .add_modifier(Modifier::BOLD),
            )];
            body = fit_right(cells, &right, hint, avail, |cells, room| {
                spans_from_cells(&fit_cells_left(cells, room), Style::new(), highlight)
            });
        }
        GitRow::Commit { commit, .. } => {
            right.push(Span::styled(short_age(now - commit.time), side_style));
            let hash_len = commit.short.chars().count();
            prefix = vec![];
            body = fit_right(cells, &right, hint, avail, |cells, room| {
                let cells = fit_cells(cells, room);
                let split = hash_len.min(cells.len());
                let mut spans =
                    spans_from_cells(&cells[..split], Style::new().fg(Color::Yellow), highlight);
                spans.extend(spans_from_cells(&cells[split..], Style::new(), highlight));
                spans
            });
        }
        GitRow::Branch { branch, .. } => {
            right.push(Span::styled(short_age(now - branch.time), side_style));
            let (mark, style) = if branch.current {
                (
                    "* ",
                    Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
                )
            } else {
                ("  ", Style::new())
            };
            avail = avail.saturating_sub(2);
            prefix = vec![Span::styled(mark, style)];
            body = fit_right(cells, &right, hint, avail, |cells, room| {
                spans_from_cells(&fit_cells(cells, room), style, highlight)
            });
        }
        GitRow::Header(..) => unreachable!("handled above"),
    }
    spans.extend(prefix);
    spans.extend(body);
    let mut line = Line::from(spans);
    if selected {
        line = line.style(Style::new().bg(SELECTED_BG).add_modifier(Modifier::BOLD));
    }
    line
}

/// The row's text fitted by `fit` into what `right` and `hint` leave of
/// `avail`, then those right-aligned
fn fit_right(
    cells: Vec<Cell>,
    right: &[Span<'static>],
    hint: &str,
    avail: usize,
    fit: impl FnOnce(Vec<Cell>, usize) -> Vec<Span<'static>>,
) -> Vec<Span<'static>> {
    let right_width: usize = right.iter().map(|s| s.content.width()).sum();
    let hint_width = if hint.is_empty() { 0 } else { hint.width() + 1 };
    let side = if right_width > 0 { right_width + 2 } else { 0 } + hint_width;
    // Too narrow for the side: just the text
    let (room, right) = if side + 8 <= avail {
        (avail - side, right)
    } else {
        (avail, &[][..])
    };
    let mut spans = fit(cells, room);
    let used: usize = spans.iter().map(|s| s.content.width()).sum();
    if !right.is_empty() || hint_width > 0 {
        let right_width: usize = right.iter().map(|s| s.content.width()).sum();
        let pad = avail.saturating_sub(used + right_width + hint_width);
        spans.push(Span::raw(" ".repeat(pad)));
        spans.extend(right.iter().cloned());
        if hint_width > 0 {
            spans.push(Span::styled(format!(" {hint}"), dim()));
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use khala_core::git::{Branch, Commit, GitSnapshot, GitUpdate, HeadInfo};

    fn text_of(lines: &[Line]) -> Vec<String> {
        lines.iter().map(line_text).collect()
    }

    fn lens_state() -> State {
        let mut state = State::new(vec![], false);
        state.mode = AppMode::GitLens {
            query: String::new(),
        };
        let update = GitUpdate {
            generation: 3,
            result: Ok(GitSnapshot {
                root: "/repo".into(),
                head: HeadInfo {
                    branch: Some("main".into()),
                    ahead_behind: Some((1, 0)),
                },
                changes: vec![
                    Change {
                        rel: "src/a.rs".into(),
                        orig: None,
                        index: '.',
                        worktree: 'M',
                        added: Some(3),
                        removed: Some(1),
                    },
                    Change {
                        rel: "new.txt".into(),
                        orig: None,
                        index: '?',
                        worktree: '?',
                        added: Some(2),
                        removed: None,
                    },
                ],
                changes_capped: false,
                commits: vec![Commit {
                    hash: "abcdef123".into(),
                    short: "abcdef1".into(),
                    author: "Ann".into(),
                    time: 0,
                    subject: "First".into(),
                }],
                branches: vec![Branch {
                    name: "my branch".into(),
                    current: false,
                    short: "abcdef1".into(),
                    time: 0,
                    subject: "First".into(),
                }],
            }),
        };
        (state.items, state.git_rows) = khala_app::git::convert_git_update(&update, "");
        state.last_git_update = Some(update);
        state
    }

    #[test]
    fn diffs_are_coloured_and_hunks_found() {
        let diff = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n\
@@ -1,3 +1,4 @@ fn x\n one\n-two\n+2\n three\n@@ -10 +11,2 @@\n+new\n";
        let mut lines = Vec::new();
        assert!(!diff_lines(diff, &mut lines));
        assert_eq!(lines[4].style.fg, Some(Color::Cyan));
        assert_eq!(lines[6].style.fg, Some(Color::Red));
        assert_eq!(lines[7].style.fg, Some(Color::Green));
        assert_eq!(lines[2].style.fg, None);
        let preview = Preview {
            path: "/repo".into(),
            lines,
            complete: true,
            truncated: false,
        };
        assert_eq!(
            hunks(&preview),
            [
                Hunk {
                    index: 4,
                    file_line: Some(2)
                },
                Hunk {
                    index: 9,
                    file_line: Some(11)
                },
            ]
        );
        assert_eq!(edit_line(Some(&preview), 1), Some(11));
        assert_eq!(edit_line(Some(&preview), 7), Some(2));
        assert_eq!(edit_line(None, 0), None);

        let state = lens_state();
        let hits = preview_hits(&state, Some(&preview));
        assert_eq!(hits.iter().map(|h| h.line).collect::<Vec<_>>(), [5, 10]);
    }

    #[test]
    fn targets_per_row() {
        let mut state = lens_state();
        // The header has none
        state.selected = 0;
        assert_eq!(preview_target(&state, false), None);
        assert!(!has_preview(&state));
        state.selected = 1;
        assert!(matches!(
            preview_target(&state, false),
            Some(Target::Git(GitTarget {
                generation: 3,
                kind: GitPreview::Diff(_),
                ..
            }))
        ));
        assert_eq!(
            preview_target(&state, true),
            Some(Target::File("/repo/src/a.rs".into()))
        );
        // Untracked: the file itself
        state.selected = 2;
        assert_eq!(
            preview_target(&state, false),
            Some(Target::File("/repo/new.txt".into()))
        );
        state.selected = 4;
        assert!(matches!(
            preview_target(&state, false),
            Some(Target::Git(GitTarget { kind: GitPreview::Commit(h), .. })) if h == "abcdef123"
        ));
    }

    #[test]
    fn picks_per_row() {
        let mut state = lens_state();
        let enter = Input::Key(KeyCombo::new(Key::Enter, Modifiers::NONE));
        let edit = Input::Key(KeyCombo::new(Key::Letter('e'), Modifiers::CTRL));
        state.selected = 1;
        assert_eq!(
            pick_for(&enter, &state),
            Some(Pick::Insert("/repo/src/a.rs".into()))
        );
        assert_eq!(
            pick_for(&edit, &state),
            Some(Pick::Edit("/repo/src/a.rs".into(), None))
        );
        state.selected = 4;
        assert_eq!(pick_for(&enter, &state), Some(Pick::Text("abcdef1".into())));
        assert_eq!(pick_for(&edit, &state), None);
        state.selected = 6;
        assert_eq!(
            pick_for(&enter, &state),
            Some(Pick::Command("git switch 'my branch'".into()))
        );
        state.selected = 0;
        assert_eq!(pick_for(&enter, &state), None);
        let click = Input::ClickItem {
            index: 4,
            button: MouseButton::Primary,
        };
        assert_eq!(pick_for(&click, &state), Some(Pick::Text("abcdef1".into())));
    }

    #[test]
    fn rows_and_status() {
        let state = lens_state();
        let line = |i: usize| line_text(&row_line(&state.git_rows[i], None, 40, false, ""));
        assert_eq!(line(0), "  CHANGES 2");
        let change = line(1);
        assert!(change.starts_with("  M  src/a.rs"), "{change:?}");
        assert!(change.ends_with("+3 \u{2212}1"), "{change:?}");
        assert_eq!(change.width(), 40);
        assert!(line(4).starts_with("  abcdef1 First"));
        assert!(line(6).starts_with("    my branch"));
        assert_eq!(
            line_text(&status_line(&state)),
            "main \u{2191}1 \u{b7} 2 changed"
        );
        let mut loading = state.clone();
        loading.last_git_update = None;
        assert_eq!(line_text(&status_line(&loading)), "\u{27f3}");
        // Narrow: the counts give way
        let narrow = line_text(&row_line(&state.git_rows[1], None, 12, true, ""));
        assert!(!narrow.contains('+'), "{narrow:?}");
    }

    #[test]
    fn branch_and_error_previews_are_notes() {
        let dir = tempfile::tempdir().unwrap();
        let target = GitTarget {
            root: dir.path().to_path_buf(),
            generation: 1,
            kind: GitPreview::Commit("deadbeef".into()),
        };
        // Not a repository, or git missing: either way a note, no panic
        let (lines, _) = build(&target);
        assert_eq!(lines.len(), 1, "{:?}", text_of(&lines));
    }
}
