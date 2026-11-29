//! Custom source items in the terminal: their tag column and their preview.
//!
//! Items with a path are previewed like files. The others show their
//! fields, or, if the source has a `preview_cmd`, its output: run on a
//! worker thread like [`crate::preview::Previewer`] does with files, so a
//! slow command (`ssh -G` resolving a host) never blocks typing. Commands
//! that take longer than [`TIMEOUT`] are killed.

use crate::preview::Preview;
use khala_app::sources::SourceRow;
use khala_app::{AppMode, State};
use khala_core::sources::{SourceCommand, SourceDef, item_env};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::collections::VecDeque;
use std::io::Read;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::time::Duration;

/// Columns of the tag, and the space after it
pub const TAG_WIDTH: u16 = khala_core::sources::MAX_TAG_CHARS as u16 + 1;
/// A preview command gets this long
pub const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_READ: u64 = 256 * 1024;
const MAX_LINES: usize = 2000;
const CACHE_SIZE: usize = 32;
/// Tag colors for sources that don't set one, picked by name
const PALETTE: [Color; 6] = [
    Color::Green,
    Color::Magenta,
    Color::Yellow,
    Color::Blue,
    Color::Cyan,
    Color::Red,
];

/// The color of a source's tag: its `color`, else one picked by its name
pub fn tag_color(def: &SourceDef) -> Color {
    let named = def
        .color
        .as_deref()
        .and_then(|c| match c.to_ascii_lowercase().as_str() {
            "red" => Some(Color::Red),
            "green" => Some(Color::Green),
            "yellow" => Some(Color::Yellow),
            "blue" => Some(Color::Blue),
            "magenta" => Some(Color::Magenta),
            "cyan" => Some(Color::Cyan),
            "gray" | "grey" => Some(Color::Gray),
            _ => None,
        });
    named.unwrap_or_else(|| {
        let hash = def.name.bytes().fold(0usize, |h, b| {
            h.wrapping_mul(31).wrapping_add(usize::from(b))
        });
        PALETTE[hash % PALETTE.len()]
    })
}

/// Whether the list shows a tag column: it has source items
pub fn has_tags(state: &State) -> bool {
    (0..state.source_rows.len()).any(|i| state.source_row(i).is_some())
}

/// The tag cell of row `index`: the source's tag, `file` for files mixed
/// with source items
pub fn tag(state: &State, index: usize) -> Span<'static> {
    let width = usize::from(TAG_WIDTH);
    match state.source_row(index) {
        Some(row) => Span::styled(
            format!("{:<width$}", row.def.tag),
            Style::new().fg(tag_color(&row.def)),
        ),
        None if state.items.get(index).is_some_and(|i| i.path.is_some()) => Span::styled(
            format!("{:<width$}", "file"),
            Style::new().fg(Color::DarkGray),
        ),
        None => Span::raw(" ".repeat(width)),
    }
}

/// The source item to preview by its fields or `preview_cmd`: the selected
/// one, or the one whose actions are open. Items with a path are previewed
/// as files instead.
pub fn preview_row(state: &State) -> Option<&SourceRow> {
    let row = match &state.mode {
        AppMode::SourceMenu { row, .. } => row,
        _ => state.source_row(state.selected)?,
    };
    row.item.path.is_none().then_some(row)
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

/// What the preview shows without a `preview_cmd`: the item's fields and
/// what Enter does
pub fn details(row: &SourceRow) -> Preview {
    let item = &row.item;
    let mut lines = vec![
        Line::styled(format!("{} \u{b7} {}", row.def.title, item.title), dim()),
        Line::default(),
    ];
    let field = |name: &str, value: &str| {
        Line::from(vec![
            Span::styled(format!("{name:<12}"), dim()),
            Span::raw(clean(value)),
        ])
    };
    lines.push(field("Title", &item.title));
    for (name, value) in [
        (
            "Description",
            Some(&item.description).filter(|d| !d.is_empty()),
        ),
        ("ID", item.id.as_ref()),
        ("URL", item.url.as_ref()),
    ] {
        if let Some(value) = value {
            lines.push(field(name, value));
        }
    }
    lines.push(field("Key", &row.key));
    if let Some(action) = &row.def.action {
        let command = SourceCommand::new(&row.def, item, action);
        lines.push(Line::default());
        lines.push(Line::styled("ACTION", dim().add_modifier(Modifier::BOLD)));
        lines.push(Line::from(vec![
            Span::styled("\u{23ce}  ", Style::new().fg(Color::Blue)),
            Span::raw(clean(&command.command_line())),
        ]));
    }
    Preview {
        path: PathBuf::from(&row.key),
        lines,
        complete: true,
        truncated: false,
    }
}

/// Control characters (and ANSI color codes, which many tools print) out,
/// tabs expanded
fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                // CSI: ESC [ params final-byte
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
            }
            '\t' => out.push_str("    "),
            '\r' | '\n' => {}
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// Runs `command` for at most [`TIMEOUT`]; its stdout as preview lines, or
/// why there's none
fn run_preview(command: &SourceCommand) -> (Vec<Line<'static>>, bool) {
    let note = |text: String| {
        (
            vec![Line::styled(text, dim().add_modifier(Modifier::ITALIC))],
            false,
        )
    };
    let mut process = command.command();
    process
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(e) => return note(format!("cannot run preview_cmd: {e}")),
    };
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return note("cannot run preview_cmd".into());
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut err = String::new();
        let _ = stdout.take(MAX_READ).read_to_end(&mut out);
        let _ = stderr.take(MAX_READ).read_to_string(&mut err);
        let _ = tx.send((out, err));
    });
    let Ok((out, err)) = rx.recv_timeout(TIMEOUT) else {
        let _ = child.kill();
        let _ = child.wait();
        return note(format!(
            "preview_cmd took longer than {}s",
            TIMEOUT.as_secs()
        ));
    };
    let status = child.wait();
    let text = String::from_utf8_lossy(&out);
    if text.trim().is_empty() {
        let why = err.lines().map(str::trim).find(|l| !l.is_empty());
        return match (why, status) {
            (Some(why), _) => note(why.to_owned()),
            (None, Ok(s)) if !s.success() => note(format!("preview_cmd failed ({s})")),
            _ => note("no preview".into()),
        };
    }
    let truncated = out.len() as u64 >= MAX_READ || text.lines().count() > MAX_LINES;
    let lines = text
        .lines()
        .take(MAX_LINES)
        .map(|l| Line::raw(clean(l)))
        .collect();
    (lines, truncated)
}

#[derive(Default)]
struct Slots {
    wanted: Option<(String, SourceCommand)>,
    last_requested: Option<String>,
    cache: VecDeque<Arc<Preview>>,
    exit: bool,
}

struct Shared {
    slots: Mutex<Slots>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Runs `preview_cmd`s on a worker thread, the latest wish first
pub struct SourcePreviewer {
    shared: Arc<Shared>,
}

impl SourcePreviewer {
    pub fn new(notify: impl Fn() + Send + 'static) -> Self {
        let shared = Arc::new(Shared {
            slots: Mutex::new(Slots::default()),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("khala-source-preview".into())
            .spawn(move || run(&worker, notify))
            .expect("spawn source preview thread");
        Self { shared }
    }

    /// Asks for the preview of `row`, if its source has a `preview_cmd`
    pub fn request(&self, row: &SourceRow) {
        let Some(cmd) = &row.def.preview_cmd else {
            return;
        };
        let mut slots = self.shared.lock();
        if slots.last_requested.as_deref() == Some(&row.key) {
            return;
        }
        slots.last_requested = Some(row.key.clone());
        if slots
            .cache
            .iter()
            .any(|p| p.path.as_os_str() == row.key.as_str())
        {
            return;
        }
        let command = SourceCommand {
            key: row.key.clone(),
            shell_cmd: cmd.clone(),
            shell: row.def.shell.clone(),
            env: item_env(&row.item),
        };
        slots.wanted = Some((row.key.clone(), command));
        drop(slots);
        self.shared.wake.notify_one();
    }

    /// The preview of `row`: its details, or its command's output once
    /// that's there
    pub fn get(&self, row: &SourceRow) -> Option<Arc<Preview>> {
        if row.def.preview_cmd.is_none() {
            return Some(Arc::new(details(row)));
        }
        self.shared
            .lock()
            .cache
            .iter()
            .find(|p| p.path.as_os_str() == row.key.as_str())
            .cloned()
    }
}

impl Drop for SourcePreviewer {
    fn drop(&mut self) {
        self.shared.lock().exit = true;
        self.shared.wake.notify_one();
    }
}

fn run(shared: &Shared, notify: impl Fn()) {
    loop {
        let (key, command) = {
            let mut slots = shared.lock();
            loop {
                if slots.exit {
                    return;
                }
                if let Some(wanted) = slots.wanted.take() {
                    break wanted;
                }
                slots = shared
                    .wake
                    .wait(slots)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let (lines, truncated) = run_preview(&command);
        let mut slots = shared.lock();
        if slots.cache.len() >= CACHE_SIZE {
            slots.cache.pop_front();
        }
        slots.cache.push_back(Arc::new(Preview {
            path: PathBuf::from(key),
            lines,
            complete: true,
            truncated,
        }));
        drop(slots);
        notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khala_core::sources::{parse_line, parse_source};

    fn row(preview_cmd: Option<&str>) -> SourceRow {
        let mut text = "title=SSH\nlist_cmd=x\naction=ssh \"$ID\"\n".to_owned();
        if let Some(cmd) = preview_cmd {
            text.push_str(&format!("preview_cmd={cmd}\n"));
        }
        let shell = khala_core::config::Config::default().default_shell;
        let def = parse_source("ssh", &text, &shell, &mut Vec::new()).unwrap();
        let item = parse_line(r#"{"title":"db","id":"h1","description":"10.0.0.1"}"#).unwrap();
        SourceRow {
            key: khala_core::sources::key("ssh", &item),
            def: Arc::new(def),
            item,
        }
    }

    fn text(preview: &Preview) -> Vec<String> {
        preview
            .lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn details_show_fields_and_action() {
        let lines = text(&details(&row(None)));
        assert_eq!(lines[0], "SSH \u{b7} db");
        assert!(
            lines
                .iter()
                .any(|l| l == &format!("{:<12}10.0.0.1", "Description"))
        );
        assert!(lines.iter().any(|l| l.ends_with("source:ssh:h1")));
        assert_eq!(lines.last().unwrap(), "\u{23ce}  ssh h1");
    }

    #[test]
    fn ansi_codes_are_dropped() {
        assert_eq!(
            clean("\u{1b}[1;31mred\u{1b}[0m\tx\u{7}"),
            "red    x\u{fffd}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn preview_cmd_output_is_the_preview() {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let previewer = SourcePreviewer::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let row = row(Some(
            "printf 'Host %s\\nfrom %s\\n' \"$ID\" \"$DESCRIPTION\"",
        ));
        assert!(previewer.get(&row).is_none());
        previewer.request(&row);
        rx.recv_timeout(Duration::from_secs(10)).expect("a preview");
        let preview = previewer.get(&row).unwrap();
        assert_eq!(text(&preview), ["Host h1", "from 10.0.0.1"]);

        let failing = SourceCommand {
            shell_cmd: "echo nope >&2; exit 1".into(),
            ..SourceCommand::new(&row.def, &row.item, "")
        };
        let (lines, _) = run_preview(&failing);
        assert_eq!(lines[0].spans[0].content, "nope");
    }
}
