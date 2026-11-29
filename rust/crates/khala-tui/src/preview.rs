//! The preview pane's content: text files with syntax highlighting,
//! directories as an `ls -l`-style listing.
//!
//! Previews are built on a worker thread, so reading a file on a slow
//! (network) mount never blocks typing or navigation. The UI asks for the
//! selected path with [`Previewer::request`] on every frame (repeats are
//! free) and draws [`Previewer::get`] once it's there; the worker calls
//! `notify` whenever a preview changed. Text is highlighted in batches: the
//! first screenful shows right away, the rest is appended while the UI goes
//! on, and a request for another path abandons the rest. The last few
//! previews are cached, so moving back and forth is instant.
//!
//! Besides paths, the worker previews what the git lens lists (a change's
//! diff, a commit, a branch's log): see [`Target`] and [`crate::git_lens`].

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::collections::VecDeque;
use std::fs::{self, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::SystemTime;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

/// Lines of a text file to preview, at most
pub const MAX_LINES: usize = 5000;
/// Entries of a directory to list, at most (each one is a `stat`, which is
/// slow on network mounts)
const MAX_DIR_ENTRIES: usize = 1000;
/// Read at most this much of a file
const MAX_READ: usize = 1024 * 1024;
/// Longer lines are cut before highlighting (minified files)
const MAX_LINE_LEN: usize = 1000;
/// A NUL byte in this prefix makes a file binary
const BINARY_SNIFF: usize = 8 * 1024;
/// Lines highlighted before the preview first shows, then per batch
const FIRST_BATCH: usize = 100;
const BATCH: usize = 500;
const TAB: &str = "    ";
const CACHE_SIZE: usize = 32;
const THEME: &str = "base16-ocean.dark";

/// What to preview
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A file or directory
    File(PathBuf),
    /// Something the git lens lists
    Git(crate::git_lens::GitTarget),
}

impl From<&Path> for Target {
    fn from(path: &Path) -> Self {
        Target::File(path.to_path_buf())
    }
}

impl From<&PathBuf> for Target {
    fn from(path: &PathBuf) -> Self {
        Target::File(path.clone())
    }
}

impl From<&Target> for Target {
    fn from(target: &Target) -> Self {
        target.clone()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub path: PathBuf,
    pub lines: Vec<Line<'static>>,
    /// All lines are there (a text preview is built in batches)
    pub complete: bool,
    /// The file or directory has more than the preview shows
    pub truncated: bool,
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn note(text: impl Into<String>) -> Vec<Line<'static>> {
    vec![Line::styled(
        text.into(),
        dim().add_modifier(Modifier::ITALIC),
    )]
}

/// Syntax definitions and the theme: loading them takes a while, so the
/// worker does it once, on first use
pub struct Highlighter {
    syntaxes: SyntaxSet,
    theme: Theme,
}

impl Highlighter {
    pub fn new() -> Self {
        let mut themes = ThemeSet::load_defaults().themes;
        Self {
            syntaxes: SyntaxSet::load_defaults_newlines(),
            theme: themes.remove(THEME).unwrap_or_default(),
        }
    }
}

/// A preview on its way: either done in one go, or text to highlight batch
/// by batch
pub enum Build<'h> {
    Done {
        lines: Vec<Line<'static>>,
        truncated: bool,
    },
    Text(Box<TextJob<'h>>),
}

/// Starts the preview of `path`: file, directory, or a note why not
pub fn start<'h>(path: &Path, highlighter: &'h Highlighter) -> Build<'h> {
    let done = |lines| Build::Done {
        lines,
        truncated: false,
    };
    match fs::metadata(path) {
        Err(e) => done(note(format!("cannot read: {e}"))),
        Ok(meta) if meta.is_dir() => {
            let (lines, truncated) = directory(path);
            Build::Done { lines, truncated }
        }
        Ok(meta) if !meta.is_file() => done(note("not a regular file")),
        Ok(meta) => file(path, meta.len(), highlighter),
    }
}

/// Starts the preview of `target`
pub fn start_target<'h>(target: &Target, highlighter: &'h Highlighter) -> Build<'h> {
    match target {
        Target::File(path) => start(path, highlighter),
        Target::Git(git) => {
            let (lines, truncated) = crate::git_lens::build(git);
            Build::Done { lines, truncated }
        }
    }
}

/// The whole preview of `path` at once
#[cfg(test)]
pub fn build(path: &Path, highlighter: &Highlighter) -> Vec<Line<'static>> {
    match start(path, highlighter) {
        Build::Done { lines, .. } => lines,
        Build::Text(mut job) => job.rest(),
    }
}

fn file<'h>(path: &Path, size: u64, highlighter: &'h Highlighter) -> Build<'h> {
    let done = |lines| Build::Done {
        lines,
        truncated: false,
    };
    let mut bytes = Vec::new();
    let read = fs::File::open(path).and_then(|f| f.take(MAX_READ as u64).read_to_end(&mut bytes));
    if let Err(e) = read {
        return done(note(format!("cannot read: {e}")));
    }
    if bytes.is_empty() {
        return done(note("empty file"));
    }
    if bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0) {
        return done(note(format!("binary file, {}", human_size(size))));
    }
    // A read that stopped mid-line leaves a partial last line: fine, the
    // preview says it's truncated
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let mut job = TextJob::new(text, path, highlighter);
    job.truncated = size > MAX_READ as u64;
    Build::Text(Box::new(job))
}

/// Highlights a text a batch of lines at a time, at most [`MAX_LINES`]. The
/// syntax comes from the file name, then the first line (shebangs), else
/// plain text.
pub struct TextJob<'h> {
    text: String,
    /// Byte offset of the next line
    pos: usize,
    lines_done: usize,
    highlighter: HighlightLines<'h>,
    syntaxes: &'h SyntaxSet,
    pub truncated: bool,
}

impl<'h> TextJob<'h> {
    pub fn new(text: String, path: &Path, highlighter: &'h Highlighter) -> Self {
        let set = &highlighter.syntaxes;
        let syntax = path
            .extension()
            .and_then(|e| set.find_syntax_by_extension(&e.to_string_lossy()))
            .or_else(|| {
                path.file_name()
                    .and_then(|n| set.find_syntax_by_extension(&n.to_string_lossy()))
            })
            .or_else(|| {
                text.lines()
                    .next()
                    .and_then(|l| set.find_syntax_by_first_line(l))
            })
            .unwrap_or_else(|| set.find_syntax_plain_text());
        Self {
            highlighter: HighlightLines::new(syntax, &highlighter.theme),
            syntaxes: set,
            text,
            pos: 0,
            lines_done: 0,
            truncated: false,
        }
    }

    pub fn is_done(&self) -> bool {
        self.pos >= self.text.len() || self.lines_done >= MAX_LINES
    }

    /// The next (up to) `n` lines
    pub fn batch(&mut self, n: usize) -> Vec<Line<'static>> {
        let mut lines = Vec::with_capacity(n);
        while lines.len() < n && !self.is_done() {
            let raw = LinesWithEndings::from(&self.text[self.pos..])
                .next()
                .unwrap_or_default();
            lines.push(highlight_line(&mut self.highlighter, self.syntaxes, raw));
            self.pos += raw.len();
            self.lines_done += 1;
        }
        if self.lines_done >= MAX_LINES && self.pos < self.text.len() {
            self.truncated = true;
        }
        lines
    }

    /// All remaining lines
    #[cfg(test)]
    pub fn rest(&mut self) -> Vec<Line<'static>> {
        self.batch(MAX_LINES)
    }
}

/// One line, ending in its newline, as the grammar expects
fn highlight_line(h: &mut HighlightLines, syntaxes: &SyntaxSet, raw: &str) -> Line<'static> {
    let cut_line;
    let raw = if raw.len() > MAX_LINE_LEN {
        // The grammar expects every line to end in a newline
        cut_line = format!("{}\n", cut(raw, MAX_LINE_LEN));
        cut_line.as_str()
    } else {
        raw
    };
    let spans = match h.highlight_line(raw, syntaxes) {
        Ok(regions) => regions
            .into_iter()
            .filter_map(|(style, piece)| {
                let piece = clean(piece);
                (!piece.is_empty()).then(|| {
                    let c = style.foreground;
                    Span::styled(piece, Style::new().fg(Color::Rgb(c.r, c.g, c.b)))
                })
            })
            .collect(),
        // A grammar that fails mid-file: the rest stays plain
        Err(_) => vec![Span::raw(clean(raw))],
    };
    Line::from(spans)
}

/// Highlighted lines of `text`, all at once
#[cfg(test)]
pub fn highlight(text: &str, path: &Path, highlighter: &Highlighter) -> Vec<Line<'static>> {
    TextJob::new(text.to_owned(), path, highlighter).rest()
}

/// `s` cut to at most `max` bytes at a char boundary, keeping a line end
fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Tabs expanded, line ends dropped, other control characters replaced so
/// they can't mess up the terminal
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\t' => out.push_str(TAB),
            '\n' | '\r' => {}
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// `ls -l`-like: type and permissions, size, modification time, name.
/// Sorted by name; directories marked with a trailing `/`. Also whether
/// there were more entries than listed.
fn directory(path: &Path) -> (Vec<Line<'static>>, bool) {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) => return (note(format!("cannot read: {e}")), false),
    };
    let mut names: Vec<_> = entries.filter_map(Result::ok).collect();
    if names.is_empty() {
        return (note("empty directory"), false);
    }
    names.sort_by_key(|e| e.file_name());
    let total = names.len();
    let mut lines = vec![Line::styled(
        format!("{total} {}", if total == 1 { "entry" } else { "entries" }),
        dim(),
    )];
    let now = SystemTime::now();
    for entry in names.iter().take(MAX_DIR_ENTRIES) {
        let name = clean(&entry.file_name().to_string_lossy());
        // Not following links, like ls -l
        let Ok(meta) = entry.path().symlink_metadata() else {
            lines.push(Line::from(vec![
                Span::styled(format!("{:<10} {:>6} {:>12} ", "?", "", ""), dim()),
                Span::raw(name),
            ]));
            continue;
        };
        let kind = meta.file_type();
        let (name_style, suffix) = if kind.is_dir() {
            (
                Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
                "/".to_owned(),
            )
        } else if kind.is_symlink() {
            let target = fs::read_link(entry.path())
                .map(|t| format!(" -> {}", clean(&t.to_string_lossy())))
                .unwrap_or_default();
            (Style::new().fg(Color::Cyan), target)
        } else if is_executable(&meta) {
            (Style::new().fg(Color::Green), String::new())
        } else {
            (Style::new(), String::new())
        };
        let size = if kind.is_dir() {
            String::new()
        } else {
            human_size(meta.len())
        };
        let modified = meta
            .modified()
            .map(|t| format_time(t, now))
            .unwrap_or_default();
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} {size:>6} {modified:>12} ", mode_string(&meta)),
                dim(),
            ),
            Span::styled(name, name_style),
            Span::styled(suffix, dim()),
        ]));
    }
    (lines, total > MAX_DIR_ENTRIES)
}

#[cfg(unix)]
fn is_executable(meta: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.is_file() && meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &Metadata) -> bool {
    false
}

/// `drwxr-xr-x` on unix; elsewhere the type and whether it's read-only
#[cfg(unix)]
fn mode_string(meta: &Metadata) -> String {
    use std::os::unix::fs::PermissionsExt;
    let kind = meta.file_type();
    let mut s = String::with_capacity(10);
    s.push(if kind.is_dir() {
        'd'
    } else if kind.is_symlink() {
        'l'
    } else {
        '-'
    });
    let mode = meta.permissions().mode();
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 0o7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    s
}

#[cfg(not(unix))]
fn mode_string(meta: &Metadata) -> String {
    let kind = if meta.is_dir() { 'd' } else { '-' };
    let rw = if meta.permissions().readonly() {
        "r-"
    } else {
        "rw"
    };
    format!("{kind}{rw}{:7}", "")
}

/// `1.5K`, `12M`, like `ls -lh`
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["", "K", "M", "G", "T", "P"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes}")
    } else if value < 10.0 {
        format!("{value:.1}{}", UNITS[unit])
    } else {
        format!("{value:.0}{}", UNITS[unit])
    }
}

/// `Nov 28 20:17` within the last half year, else `Nov 28  2025`, like ls,
/// in local time
fn format_time(t: SystemTime, now: SystemTime) -> String {
    let secs = |t: SystemTime| match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    let t = secs(t);
    format_time_at(t, secs(now), utc_offset(t))
}

/// [`format_time`] on unix seconds, `offset` seconds east of UTC
fn format_time_at(t: i64, now: i64, offset: i64) -> String {
    let local = t + offset;
    let (year, month, day) = civil_from_days(local.div_euclid(86_400));
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][month as usize - 1];
    const HALF_YEAR: i64 = 182 * 86_400;
    if (now - t).abs() < HALF_YEAR {
        let in_day = local.rem_euclid(86_400);
        format!(
            "{month} {day:>2} {:02}:{:02}",
            in_day / 3600,
            in_day % 3600 / 60
        )
    } else {
        format!("{month} {day:>2}  {year}")
    }
}

/// The local time zone's offset from UTC at `t` (it changes with daylight
/// saving time), from the C library
#[cfg(unix)]
fn utc_offset(t: i64) -> i64 {
    // i64 on 64-bit platforms; far-off times may wrap on 32-bit ones, which
    // only skews the offset
    let t = t as libc::time_t;
    // SAFETY: localtime_r only writes the `tm` we own; all-zero is a valid tm
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return 0;
    }
    // c_long: i64 here, i32 on 32-bit platforms
    #[allow(clippy::useless_conversion)]
    i64::from(tm.tm_gmtoff)
}

/// Without a time zone database: UTC
#[cfg(not(unix))]
fn utc_offset(_t: i64) -> i64 {
    0
}

/// Days since 1970-01-01 to (year, month 1-12, day 1-31); Howard Hinnant's
/// `civil_from_days`
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[derive(Default)]
struct Slots {
    /// What the UI wants; taken by the worker
    wanted: Option<Target>,
    /// The last target asked for, so repeated requests are free
    last_requested: Option<Target>,
    /// Most recent last. Shared with the UI, which only reads them.
    cache: VecDeque<(Target, Arc<Preview>)>,
    /// What the worker is on
    building: Option<Target>,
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

/// Builds previews on a worker thread. Dropping it lets the worker finish
/// the preview at hand and exit; it isn't joined, since a read on a hung
/// mount could take forever.
pub struct Previewer {
    shared: Arc<Shared>,
}

impl Previewer {
    pub fn new(notify: impl Fn() + Send + 'static) -> Self {
        let shared = Arc::new(Shared {
            slots: Mutex::new(Slots::default()),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("khala-preview".into())
            .spawn(move || run(&worker, notify))
            .expect("spawn preview thread");
        Self { shared }
    }

    /// Asks for the preview of `target` (a path, or a [`Target`]), unless
    /// it's cached or already asked for
    pub fn request(&self, target: impl Into<Target>) {
        let target = target.into();
        let mut slots = self.shared.lock();
        if slots.last_requested.as_ref() == Some(&target) {
            return;
        }
        slots.last_requested = Some(target.clone());
        // An incomplete preview was abandoned for another path: build again
        if slots.cache.iter().any(|(t, p)| *t == target && p.complete)
            || slots.building.as_ref() == Some(&target)
        {
            return;
        }
        // Replaces an older wish the worker hasn't started on
        slots.wanted = Some(target);
        drop(slots);
        self.shared.wake.notify_one();
    }

    /// The preview of `target` (a path, or a [`Target`]), as far as it's
    /// built
    pub fn get(&self, target: impl Into<Target>) -> Option<Arc<Preview>> {
        let target = target.into();
        self.shared
            .lock()
            .cache
            .iter()
            .find(|(t, _)| *t == target)
            .map(|(_, p)| Arc::clone(p))
    }
}

impl Drop for Previewer {
    fn drop(&mut self) {
        self.shared.lock().exit = true;
        self.shared.wake.notify_one();
    }
}

fn run(shared: &Shared, notify: impl Fn()) {
    let mut highlighter = None;
    loop {
        let target = {
            let mut slots = shared.lock();
            loop {
                if slots.exit {
                    return;
                }
                if let Some(target) = slots.wanted.take() {
                    slots.building = Some(target.clone());
                    break target;
                }
                slots = shared
                    .wake
                    .wait(slots)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let highlighter = highlighter.get_or_insert_with(Highlighter::new);
        match start_target(&target, highlighter) {
            Build::Done { lines, truncated } => {
                publish(shared, &target, lines, true, truncated, true);
                notify();
            }
            Build::Text(mut job) => {
                let mut first = true;
                loop {
                    let lines = job.batch(if first { FIRST_BATCH } else { BATCH });
                    let done = job.is_done();
                    publish(shared, &target, lines, done, job.truncated, first);
                    notify();
                    first = false;
                    // Another path is wanted: leave this one incomplete
                    if done || shared.lock().wanted.is_some() {
                        break;
                    }
                }
            }
        }
        shared.lock().building = None;
    }
}

/// Puts `lines` into the cache: as a fresh preview (`replace`), or appended
/// to the one being built
fn publish(
    shared: &Shared,
    target: &Target,
    lines: Vec<Line<'static>>,
    complete: bool,
    truncated: bool,
    replace: bool,
) {
    let mut slots = shared.lock();
    let existing = slots.cache.iter().position(|(t, _)| t == target);
    if !replace && let Some(i) = existing {
        // The UI holds its copy only while drawing, so this rarely clones
        let preview = Arc::make_mut(&mut slots.cache[i].1);
        preview.lines.extend(lines);
        preview.complete = complete;
        preview.truncated = truncated;
        return;
    }
    if let Some(i) = existing {
        slots.cache.remove(i);
    }
    if slots.cache.len() >= CACHE_SIZE {
        slots.cache.pop_front();
    }
    let path = match target {
        Target::File(path) => path.clone(),
        Target::Git(git) => git.root.clone(),
    };
    slots.cache.push_back((
        target.clone(),
        Arc::new(Preview {
            path,
            lines,
            complete,
            truncated,
        }),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn text_of(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn source_files_are_highlighted() {
        let h = Highlighter::new();
        let lines = highlight("fn main() {\n\tlet x = 1;\n}\n", Path::new("a.rs"), &h);
        assert_eq!(text_of(&lines), ["fn main() {", "    let x = 1;", "}"]);
        // More than one colour on the first line: it was parsed as Rust
        let colours: std::collections::HashSet<_> =
            lines[0].spans.iter().map(|s| s.style.fg).collect();
        assert!(colours.len() > 1, "{lines:?}");
    }

    #[test]
    fn shebang_picks_the_syntax() {
        let h = Highlighter::new();
        let plain = highlight("echo hi\n", Path::new("script"), &h);
        let shell = highlight("#!/bin/sh\necho hi\n", Path::new("script"), &h);
        let colours = |l: &Line| l.spans.iter().map(|s| s.style.fg).collect::<Vec<_>>();
        assert_eq!(colours(&plain[0]).len(), 1);
        assert!(colours(&shell[1]).len() > 1, "{shell:?}");
    }

    #[test]
    fn long_and_many_lines_are_capped() {
        let h = Highlighter::new();
        let text = "x".repeat(5000) + "\n" + &"y\n".repeat(MAX_LINES + 10);
        let mut job = TextJob::new(text, Path::new("a.txt"), &h);
        let lines = job.rest();
        assert_eq!(lines.len(), MAX_LINES);
        assert!(job.is_done() && job.truncated);
        assert_eq!(lines[0].width(), MAX_LINE_LEN);
        // The cut line doesn't throw off the next one
        assert_eq!(text_of(&lines[1..2]), ["y"]);
        // Cutting never splits a character
        assert_eq!(cut("aé", 2), "a");
    }

    #[test]
    fn text_comes_in_batches() {
        let h = Highlighter::new();
        let mut job = TextJob::new("a\nb\nc\n".into(), Path::new("a.txt"), &h);
        assert_eq!(text_of(&job.batch(2)), ["a", "b"]);
        assert!(!job.is_done());
        assert_eq!(text_of(&job.batch(2)), ["c"]);
        assert!(job.is_done() && !job.truncated);
        assert!(job.batch(2).is_empty());
    }

    #[test]
    fn control_characters_are_cleaned() {
        assert_eq!(clean("a\tb\x1b[31m\r\n"), "a    b\u{fffd}[31m");
    }

    #[test]
    fn files_that_are_not_text() {
        let dir = tempfile::tempdir().unwrap();
        let h = Highlighter::new();
        let bin = dir.path().join("x.bin");
        fs::write(&bin, [1, 0, 2, 3]).unwrap();
        assert_eq!(text_of(&build(&bin, &h)), ["binary file, 4"]);
        let empty = dir.path().join("e.txt");
        fs::write(&empty, "").unwrap();
        assert_eq!(text_of(&build(&empty, &h)), ["empty file"]);
        let missing = text_of(&build(&dir.path().join("nope"), &h));
        assert!(missing[0].starts_with("cannot read"), "{missing:?}");
    }

    #[test]
    fn directories_list_like_ls() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("b.txt"), "hello").unwrap();
        fs::write(dir.path().join("a.txt"), "x".repeat(2048)).unwrap();
        let lines = text_of(&build(dir.path(), &Highlighter::new()));
        assert_eq!(lines[0], "3 entries");
        assert!(
            lines[1].ends_with(" a.txt") && lines[1].contains("2.0K"),
            "{lines:?}"
        );
        assert!(
            lines[2].ends_with(" b.txt") && lines[2].contains(" 5 "),
            "{lines:?}"
        );
        assert!(lines[3].ends_with(" sub/"), "{lines:?}");
        #[cfg(unix)]
        assert!(lines[3].starts_with("drwx"), "{lines:?}");

        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            text_of(&build(empty.path(), &Highlighter::new())),
            ["empty directory"]
        );
    }

    #[test]
    fn sizes_and_times() {
        assert_eq!(human_size(0), "0");
        assert_eq!(human_size(1023), "1023");
        assert_eq!(human_size(1536), "1.5K");
        assert_eq!(human_size(20 * 1024 * 1024), "20M");
        let day = |d: i64| d * 86_400;
        // 2026-11-28 is day 20_785
        let t = day(20_785) + 20 * 3600 + 17 * 60;
        assert_eq!(format_time_at(t, day(20_786), 0), "Nov 28 20:17");
        // An hour east of UTC, and past midnight there
        assert_eq!(format_time_at(t, day(20_786), 3600), "Nov 28 21:17");
        assert_eq!(format_time_at(t, day(20_786), 4 * 3600), "Nov 29 00:17");
        assert_eq!(format_time_at(day(0), day(20_786), 0), "Jan  1  1970");
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn worker_builds_and_caches_previews() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, "hello\n").unwrap();
        let (tx, rx) = mpsc::channel();
        let previewer = Previewer::new(move || {
            let _ = tx.send(());
        });
        assert_eq!(previewer.get(&file), None);
        previewer.request(&file);
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let preview = previewer.get(&file).unwrap();
        assert_eq!(text_of(&preview.lines), ["hello"]);
        assert!(preview.complete && !preview.truncated);
        // Cached: asking again builds nothing
        previewer.request(dir.path());
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        previewer.request(&file);
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(previewer.get(dir.path()).is_some());
    }

    #[test]
    fn large_files_show_early_and_fill_in() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big.txt");
        let text: String = (0..FIRST_BATCH + 2 * BATCH)
            .map(|i| format!("{i}\n"))
            .collect();
        fs::write(&file, text).unwrap();
        let (tx, rx) = mpsc::channel();
        let previewer = Previewer::new(move || {
            let _ = tx.send(());
        });
        previewer.request(&file);
        // First the start of it, then the rest appended: one update per
        // batch. Counted rather than watched, since the worker may publish
        // the next batch before the test looks at the first.
        let batches = [FIRST_BATCH, FIRST_BATCH + BATCH, FIRST_BATCH + 2 * BATCH];
        for _ in batches {
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
            let size = previewer.get(&file).unwrap().lines.len();
            assert!(batches.contains(&size), "{size} lines");
        }
        let preview = previewer.get(&file).unwrap();
        assert!(preview.complete);
        assert_eq!(preview.lines.len(), FIRST_BATCH + 2 * BATCH);
        assert_eq!(text_of(&preview.lines[..2]), ["0", "1"]);
    }
}
