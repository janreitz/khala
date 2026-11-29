//! Custom sources: searchable items that come from a shell command.
//!
//! A source is an `.ini` file in `sources/` (next to `commands/`, in the
//! installed data dir and the config dir). Its `list_cmd` prints one JSON
//! object per line, and each line becomes an item:
//!
//! ```text
//! {"title":"staging-db","description":"10.0.4.12","id":"staging-db"}
//! {"title":"Staging dashboard","url":"https://grafana.example.net/d/stg"}
//! {"title":"infra-stage","path":"~/work/infra-stage"}
//! ```
//!
//! `title` is required; `description`, `id`, `path` and `url` are optional.
//! Lines that aren't such an object are skipped and counted, so one bad line
//! doesn't lose the rest. Items with a `path` behave like files; the others
//! run the source's `action` with `ID`, `TITLE`, `URL`, `DESCRIPTION` (and
//! `ITEM_PATH`/`FILEPATH` when there's a path) in the environment.
//!
//! Like [`crate::grep`], this runs the tool instead of reimplementing it:
//! [`Sources`] runs each `list_cmd` with the configured shell on its own
//! thread, streams its output, and calls `notify` when a list changed. The
//! UI never waits for a source. Lists are kept for `refresh` seconds, also
//! across runs of khala (a cache file per source), so a TUI started for one
//! pick doesn't re-run `find` every time; `refresh=0` re-runs the command
//! once per activation instead.

use crate::config::Ini;
use crate::platform;
use crate::ranker::Notify;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// The first character of a query that searches the sources instead of
/// files: `;` alone searches all of them, `;ssh host` the one whose
/// `prefix` is `ssh`. `!`, `>`, `#`, `@` and `:` are taken.
pub const SIGIL: char = ';';
/// How often a source that is still printing reports its items
const REPORT_INTERVAL: Duration = Duration::from_millis(50);
/// At most this much of a failing command's stderr is kept
const MAX_STDERR: u64 = 16 * 1024;
/// Tags are cut to this many characters
pub const MAX_TAG_CHARS: usize = 5;

/// A source file (`sources/<name>.ini`)
#[derive(Debug, Clone, PartialEq)]
pub struct SourceDef {
    /// The file stem; part of every item's [`key`]
    pub name: String,
    pub title: String,
    /// Shown in front of the items, at most [`MAX_TAG_CHARS`]
    pub tag: String,
    /// A terminal color name for the tag (`red`, `green`, `yellow`, `blue`,
    /// `magenta`, `cyan`); frontends pick one if unset
    pub color: Option<String>,
    pub list_cmd: String,
    /// Run on Enter for items without a path
    pub action: Option<String>,
    /// Its stdout is the preview of items without a path
    pub preview_cmd: Option<String>,
    /// Seconds a list is kept; 0 re-runs `list_cmd` on every activation
    pub refresh: u64,
    /// `;<prefix> query` searches only this source
    pub prefix: Option<String>,
    /// Also rank this source's items in plain file search
    pub mix: bool,
    /// `shell` from the file, else `default_shell`
    pub shell: String,
}

/// One line of a source's output
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceItem {
    pub title: String,
    pub description: String,
    pub id: Option<String>,
    /// `~/` expanded
    pub path: Option<PathBuf>,
    pub url: Option<String>,
    /// Whether `path` is a directory, found out off the UI thread
    pub is_dir: bool,
}

/// The identity of an item, stable across runs: `source:<name>:<id>`, or the
/// title for items without an id. For history and frecency, which key
/// everything by string.
pub fn key(source: &str, item: &SourceItem) -> String {
    format!(
        "source:{source}:{}",
        item.id.as_deref().unwrap_or(&item.title)
    )
}

/// Joins lines ending in `\` with the next one, so long commands can be
/// split as in the shell. The backslash and the line break go; the next
/// line's leading whitespace stays one space.
fn join_continuations(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut continued = false;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if continued {
            out.push(' ');
            out.push_str(line.trim_start());
        } else {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
        }
        continued = out.ends_with('\\') && !line.starts_with('#');
        if continued {
            out.pop();
            while out.ends_with([' ', '\t']) {
                out.pop();
            }
        }
    }
    out
}

/// Parses one source file's text. `None` (with a warning) if it lacks a
/// title or list_cmd, or is disabled (`enabled=false`, no warning: that's
/// how a user turns off an installed source of the same name).
pub fn parse_source(
    name: &str,
    text: &str,
    default_shell: &str,
    warnings: &mut Vec<String>,
) -> Option<SourceDef> {
    let ini = Ini::parse_str(&join_continuations(text));
    if !ini.bool_or("enabled", true) {
        return None;
    }
    let string = |key: &str| {
        ini.last(key)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let (Some(title), Some(list_cmd)) = (string("title"), string("list_cmd")) else {
        warnings.push(format!("Source {name}: needs a title and a list_cmd"));
        return None;
    };
    let prefix = string("prefix").filter(|p| {
        let ok = p
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_');
        if !ok {
            warnings.push(format!(
                "Source {name}: prefix must be letters, digits, - or _: {p}"
            ));
        }
        ok
    });
    let refresh = match ini.last("refresh").map(str::trim) {
        None | Some("") => 0,
        Some(v) => v.parse().unwrap_or_else(|_| {
            warnings.push(format!("Source {name}: refresh is not a number: {v}"));
            0
        }),
    };
    let tag = string("tag").unwrap_or_else(|| title.clone());
    Some(SourceDef {
        name: name.to_owned(),
        tag: tag.chars().take(MAX_TAG_CHARS).collect(),
        title,
        color: string("color"),
        list_cmd,
        action: string("action"),
        preview_cmd: string("preview_cmd"),
        refresh,
        prefix,
        mix: ini.bool_or("mix", false),
        shell: string("shell").unwrap_or_else(|| default_shell.to_owned()),
    })
}

/// Reads `*.ini` from each dir in order; a later file with the same stem
/// replaces an earlier one (user sources override installed ones), like
/// custom commands. Sorted by name. A prefix already taken is dropped with a
/// warning.
pub fn load_sources(
    dirs: &[PathBuf],
    default_shell: &str,
    warnings: &mut Vec<String>,
) -> Vec<SourceDef> {
    let mut by_name: BTreeMap<String, Option<SourceDef>> = BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file = entry.path();
            if file.extension().and_then(|e| e.to_str()) != Some("ini") {
                continue;
            }
            let Some(name) = file.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            let text = std::fs::read(&file)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            let def = parse_source(&name, &text, default_shell, warnings);
            by_name.insert(name, def);
        }
    }
    let mut sources: Vec<SourceDef> = by_name.into_values().flatten().collect();
    let mut prefixes: Vec<String> = Vec::new();
    for source in &mut sources {
        let Some(prefix) = &source.prefix else {
            continue;
        };
        if prefixes.contains(prefix) {
            warnings.push(format!(
                "Source {}: prefix {prefix} is taken by another source",
                source.name
            ));
            source.prefix = None;
        } else {
            prefixes.push(prefix.clone());
        }
    }
    sources
}

/// `~/x` to the home directory's `x`
fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), platform::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if path == "~" => platform::home_dir().unwrap_or_else(|| path.into()),
        _ => PathBuf::from(path),
    }
}

/// One line of `list_cmd` output, if it is a JSON object with a non-empty
/// string `title`. Numbers are accepted for `id`. Doesn't touch the
/// filesystem (`is_dir` is false).
pub fn parse_line(line: &str) -> Option<SourceItem> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let object = v.as_object()?;
    let text = |key: &str| match object.get(key)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    let title = match object.get("title")? {
        Value::String(s) if !s.trim().is_empty() => s.clone(),
        _ => return None,
    };
    Some(SourceItem {
        title,
        description: text("description").unwrap_or_default(),
        id: text("id"),
        path: text("path").map(|p| expand_home(&p)),
        url: text("url"),
        is_dir: false,
    })
}

/// The items in `output` and how many non-empty lines weren't items
pub fn parse_output(output: &str) -> (Vec<SourceItem>, usize) {
    let mut items = Vec::new();
    let mut skipped = 0;
    for line in output.lines().filter(|l| !l.trim().is_empty()) {
        match parse_line(line) {
            Some(item) => items.push(item),
            None => skipped += 1,
        }
    }
    (items, skipped)
}

/// A source item's action, ready to run (or to hand to the shell, see
/// [`SourceCommand::command_line`])
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCommand {
    /// The item's [`key`]
    pub key: String,
    pub shell_cmd: String,
    pub shell: String,
    /// `ID`, `TITLE`, ... for the item
    pub env: Vec<(String, String)>,
}

/// What an item's action and preview see. `ID` falls back to the title, so
/// a source can leave out ids that equal it.
pub fn item_env(item: &SourceItem) -> Vec<(String, String)> {
    let mut env = vec![
        (
            "ID".to_owned(),
            item.id.clone().unwrap_or_else(|| item.title.clone()),
        ),
        ("TITLE".to_owned(), item.title.clone()),
        ("DESCRIPTION".to_owned(), item.description.clone()),
        ("URL".to_owned(), item.url.clone().unwrap_or_default()),
    ];
    if let Some(path) = &item.path {
        let path = path.to_string_lossy().into_owned();
        env.push(("ITEM_PATH".to_owned(), path.clone()));
        env.push(("FILEPATH".to_owned(), path));
    }
    env
}

/// Opens `$URL` with the system's handler: the action of URL items in
/// sources without one
pub fn default_url_action() -> &'static str {
    if cfg!(windows) {
        r#"start "" "%URL%""#
    } else {
        r#"xdg-open "$URL""#
    }
}

impl SourceCommand {
    pub fn new(def: &SourceDef, item: &SourceItem, shell_cmd: &str) -> Self {
        Self {
            key: key(&def.name, item),
            shell_cmd: shell_cmd.to_owned(),
            shell: def.shell.clone(),
            env: item_env(item),
        }
    }

    /// The (not yet spawned) process: the shell running the action with the
    /// item's environment
    pub fn command(&self) -> std::process::Command {
        let mut command = platform::build_custom_command(&self.shell_cmd, None, &self.shell);
        command.envs(self.env.iter().map(|(k, v)| (k, v)));
        command
    }

    /// The action as a self-contained command line, the item's variables
    /// replaced by their quoted values: what `--emit` puts into the shell's
    /// command line (and history), e.g. `ssh "$ID"` -> `ssh staging-db`
    pub fn command_line(&self) -> String {
        let line = expand_vars(&self.shell_cmd, &self.env);
        if cfg!(windows) {
            // cmd.exe's syntax, as in the default URL action
            expand_percent_vars(&line, &self.env)
        } else {
            line
        }
    }

    /// The value a `--print` of this item prints: its URL, else its id
    pub fn value(&self) -> &str {
        let var = |name: &str| {
            self.env
                .iter()
                .find(|(k, v)| k == name && !v.is_empty())
                .map(|(_, v)| v.as_str())
        };
        var("URL").or_else(|| var("ID")).unwrap_or_default()
    }
}

/// POSIX shell quoting: bare if every character is safe, otherwise single
/// quotes with embedded `'` written as `'\''`
pub fn posix_quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_-./+,:@%=".contains(c);
    if !s.is_empty() && s.chars().all(safe) && !s.starts_with('=') {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The variable at the start of `rest` (just after a `$`): `NAME` or
/// `{NAME}`, if it is one of `env`. Its value and the length it spans.
fn var_at<'e>(rest: &str, env: &'e [(String, String)]) -> Option<(&'e str, usize)> {
    let (name, len) = if let Some(braced) = rest.strip_prefix('{') {
        let end = braced.find('}')?;
        (&braced[..end], end + 2)
    } else {
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        (&rest[..end], end)
    };
    env.iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| (v.as_str(), len))
}

/// Replaces `%NAME%` for the variables in `env` by their values, as
/// cmd.exe does (it has no quoting to add); other `%` stay
pub fn expand_percent_vars(cmd: &str, env: &[(String, String)]) -> String {
    let mut out = String::with_capacity(cmd.len());
    let mut rest = cmd;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let value = after.find('%').and_then(|end| {
            let name = &after[..end];
            let value = env.iter().find(|(k, _)| k == name).map(|(_, v)| v)?;
            Some((value, end))
        });
        match value {
            Some((value, end)) => {
                out.push_str(value);
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Replaces `$NAME`, `${NAME}` and `"$NAME"` for the variables in `env` by
/// their values, quoted for a POSIX shell. Inside double quotes with other
/// text (`"user@$ID"`) the value is escaped for double quotes instead; in
/// single quotes nothing is replaced, as the shell wouldn't either.
pub fn expand_vars(cmd: &str, env: &[(String, String)]) -> String {
    #[derive(PartialEq)]
    enum Quote {
        None,
        Single,
        Double,
    }
    let mut out = String::with_capacity(cmd.len());
    let mut state = Quote::None;
    let mut i = 0;
    while i < cmd.len() {
        let rest = &cmd[i..];
        let c = rest.chars().next().unwrap_or_default();
        match (&state, c) {
            (Quote::Single, '\'') => state = Quote::None,
            (Quote::None, '\'') => state = Quote::Single,
            (Quote::None | Quote::Double, '\\') => {
                // The escaped character goes along unchanged
                let next = rest[1..].chars().next().map_or(0, char::len_utf8);
                out.push_str(&rest[..1 + next]);
                i += 1 + next;
                continue;
            }
            (Quote::None, '"') => {
                // A quoted variable on its own: replaced, quotes and all
                if let Some(after) = rest[1..].strip_prefix('$')
                    && let Some((value, len)) = var_at(after, env)
                    && after[len..].starts_with('"')
                {
                    out.push_str(&posix_quote(value));
                    i += 1 + 1 + len + 1;
                    continue;
                }
                state = Quote::Double;
            }
            (Quote::Double, '"') => state = Quote::None,
            (Quote::None | Quote::Double, '$') => {
                if let Some((value, len)) = var_at(&rest[1..], env) {
                    if state == Quote::None {
                        out.push_str(&posix_quote(value));
                    } else {
                        for v in value.chars() {
                            if matches!(v, '\\' | '"' | '$' | '`') {
                                out.push('\\');
                            }
                            out.push(v);
                        }
                    }
                    i += 1 + len;
                    continue;
                }
            }
            _ => {}
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// What a source currently has
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceStatus {
    pub items: Arc<Vec<SourceItem>>,
    /// `list_cmd` is running (the items may be a partial or an older list)
    pub running: bool,
    /// Why the last run failed: it couldn't start, or exited with an error
    /// and printed no items
    pub error: Option<String>,
    /// Lines of the last run that weren't items
    pub skipped: usize,
    /// A run finished (or the cache was read) at least once
    pub loaded: bool,
}

#[derive(Default)]
struct Slot {
    status: SourceStatus,
    /// Bumped per run, so a stale reader can't overwrite a newer list
    generation: u64,
    loaded_at: Option<Instant>,
    loaded_activation: u64,
    child: Option<Child>,
}

struct Shared {
    slots: Vec<Slot>,
    /// Bumped by [`Sources::activate`]
    activation: u64,
}

/// Runs the sources' list commands in the background and keeps their items
pub struct Sources {
    defs: Vec<Arc<SourceDef>>,
    shared: Arc<Mutex<Shared>>,
    changed: Arc<AtomicBool>,
    notify: Notify,
    /// Where lists are cached between runs of khala; `None` for no cache
    cache_dir: Option<PathBuf>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Sources {
    pub fn new(defs: Vec<SourceDef>, cache_dir: Option<PathBuf>, notify: Notify) -> Self {
        let slots = defs.iter().map(|_| Slot::default()).collect();
        Self {
            defs: defs.into_iter().map(Arc::new).collect(),
            shared: Arc::new(Mutex::new(Shared {
                slots,
                activation: 0,
            })),
            changed: Arc::new(AtomicBool::new(false)),
            notify,
            cache_dir,
        }
    }

    pub fn defs(&self) -> &[Arc<SourceDef>] {
        &self.defs
    }

    /// A new activation (the window was shown again): `refresh=0` lists are
    /// stale from now on
    pub fn activate(&self) {
        lock(&self.shared).activation += 1;
    }

    /// Starts `list_cmd` of source `index` unless its list is fresh or it's
    /// already running. Never waits.
    pub fn ensure(&self, index: usize) {
        let Some(def) = self.defs.get(index) else {
            return;
        };
        let mut shared = lock(&self.shared);
        let activation = shared.activation;
        let slot = &mut shared.slots[index];
        let fresh = match slot.loaded_at {
            None => false,
            Some(_) if def.refresh == 0 => slot.loaded_activation == activation,
            Some(at) => at.elapsed() < Duration::from_secs(def.refresh),
        };
        if slot.status.running || fresh {
            return;
        }
        slot.generation += 1;
        slot.status.running = true;
        let run = Run {
            index,
            generation: slot.generation,
            activation,
            first_load: slot.loaded_at.is_none(),
            def: Arc::clone(def),
            cache_file: self
                .cache_dir
                .as_ref()
                .filter(|_| def.refresh > 0)
                .map(|dir| dir.join(format!("{}.jsonl", def.name))),
            shared: Arc::clone(&self.shared),
            changed: Arc::clone(&self.changed),
            notify: Arc::clone(&self.notify),
        };
        drop(shared);
        std::thread::Builder::new()
            .name("khala-source".into())
            .spawn(move || run.run())
            .expect("spawn source thread");
    }

    pub fn status(&self, index: usize) -> SourceStatus {
        lock(&self.shared)
            .slots
            .get(index)
            .map(|s| s.status.clone())
            .unwrap_or_default()
    }

    /// Whether any list changed since the last call
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::SeqCst)
    }
}

impl Drop for Sources {
    fn drop(&mut self) {
        for slot in &mut lock(&self.shared).slots {
            if let Some(mut child) = slot.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

/// One run of a source's `list_cmd`, on its own thread
struct Run {
    index: usize,
    generation: u64,
    activation: u64,
    /// Nothing to show yet: partial lists are shown while it runs. A re-run
    /// keeps the old list until it's done, so it doesn't flicker.
    first_load: bool,
    def: Arc<SourceDef>,
    cache_file: Option<PathBuf>,
    shared: Arc<Mutex<Shared>>,
    changed: Arc<AtomicBool>,
    notify: Notify,
}

/// Fills in what the JSON can't say
fn finish_item(mut item: SourceItem) -> SourceItem {
    item.is_dir = item.path.as_deref().is_some_and(Path::is_dir);
    item
}

impl Run {
    fn run(self) {
        if self.first_load
            && let Some((items, skipped, age)) = self.read_cache()
        {
            self.finish(items, skipped, None, age);
            return;
        }
        let mut command = platform::build_custom_command(&self.def.list_cmd, None, &self.def.shell);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                let error = format!(
                    "Source {}: cannot run {}: {e}",
                    self.def.name, self.def.shell
                );
                self.finish(Vec::new(), 0, Some(error), Duration::ZERO);
                return;
            }
        };
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        // Read on the side, so a chatty stderr can't block the command
        let stderr = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.take(MAX_STDERR).read_to_string(&mut text);
            text
        });
        {
            let mut shared = lock(&self.shared);
            let slot = &mut shared.slots[self.index];
            if slot.generation != self.generation {
                let _ = child.kill();
                return;
            }
            slot.child = Some(child);
        }

        let mut items = Vec::new();
        let mut lines = String::new();
        let mut skipped = 0;
        let mut last_report = Instant::now();
        for line in BufReader::new(stdout).split(b'\n') {
            let Ok(line) = line else { break };
            let line = String::from_utf8_lossy(&line);
            if line.trim().is_empty() {
                continue;
            }
            match parse_line(&line) {
                Some(item) => {
                    items.push(finish_item(item));
                    lines.push_str(line.trim_end_matches('\r'));
                    lines.push('\n');
                }
                None => skipped += 1,
            }
            if self.first_load && last_report.elapsed() >= REPORT_INTERVAL {
                last_report = Instant::now();
                self.publish_partial(&items, skipped);
            }
        }

        let child = {
            let mut shared = lock(&self.shared);
            let slot = &mut shared.slots[self.index];
            if slot.generation != self.generation {
                return;
            }
            slot.child.take()
        };
        // Dropped (killed) by Sources::drop: khala is going away
        let Some(mut child) = child else { return };
        let status = child.wait();
        let message = stderr.join().unwrap_or_default();
        let ok = status.as_ref().is_ok_and(|s| s.success());
        let error = (!ok && items.is_empty()).then(|| {
            let why = message
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| match &status {
                    Ok(s) => format!("list_cmd failed ({s})"),
                    Err(e) => format!("list_cmd failed: {e}"),
                });
            format!("Source {}: {why}", self.def.name)
        });
        if ok {
            self.write_cache(&lines);
        }
        self.finish(items, skipped, error, Duration::ZERO);
    }

    fn publish_partial(&self, items: &[SourceItem], skipped: usize) {
        {
            let mut shared = lock(&self.shared);
            let slot = &mut shared.slots[self.index];
            if slot.generation != self.generation {
                return;
            }
            slot.status.items = Arc::new(items.to_vec());
            slot.status.skipped = skipped;
        }
        self.changed.store(true, Ordering::SeqCst);
        (self.notify)();
    }

    /// `age`: how old the list already is (one read from the cache)
    fn finish(&self, items: Vec<SourceItem>, skipped: usize, error: Option<String>, age: Duration) {
        {
            let mut shared = lock(&self.shared);
            let slot = &mut shared.slots[self.index];
            if slot.generation != self.generation {
                return;
            }
            // A failed re-run keeps the list it had
            if error.is_none() || slot.status.items.is_empty() {
                slot.status.items = Arc::new(items);
            }
            slot.status.running = false;
            slot.status.error = error;
            slot.status.skipped = skipped;
            slot.status.loaded = true;
            let now = Instant::now();
            slot.loaded_at = Some(now.checked_sub(age).unwrap_or(now));
            slot.loaded_activation = self.activation;
        }
        self.changed.store(true, Ordering::SeqCst);
        (self.notify)();
    }

    /// The cached list, if it is younger than `refresh`
    fn read_cache(&self) -> Option<(Vec<SourceItem>, usize, Duration)> {
        let file = self.cache_file.as_ref()?;
        let modified = std::fs::metadata(file).ok()?.modified().ok()?;
        let age = SystemTime::now().duration_since(modified).ok()?;
        if age >= Duration::from_secs(self.def.refresh) {
            return None;
        }
        let text = std::fs::read_to_string(file).ok()?;
        let (items, skipped) = parse_output(&text);
        Some((items.into_iter().map(finish_item).collect(), skipped, age))
    }

    /// Best effort: without a cache the command just runs again next time
    fn write_cache(&self, lines: &str) {
        let Some(file) = &self.cache_file else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Written aside and renamed, so a concurrent khala never reads half
        let tmp = file.with_extension(format!("jsonl.{}", std::process::id()));
        let written = std::fs::File::create(&tmp).and_then(|mut f| f.write_all(lines.as_bytes()));
        if written.is_err() || std::fs::rename(&tmp, file).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn parse(text: &str) -> (Option<SourceDef>, Vec<String>) {
        let mut warnings = Vec::new();
        let def = parse_source("ssh", text, "sh", &mut warnings);
        (def, warnings)
    }

    #[test]
    fn parses_a_source_file() {
        let (def, warnings) = parse(
            "# comment\r\ntitle=ssh hosts\nlist_cmd=awk '/^Host /{print $2}' ~/.ssh/config \\\n  | jq -Rc '{title:.}'\n\
             refresh=300\nprefix=ssh\naction=ssh \"$ID\"\npreview_cmd=ssh -G \"$ID\"\nmix=true\n",
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let def = def.unwrap();
        assert_eq!(def.name, "ssh");
        assert_eq!(def.title, "ssh hosts");
        assert_eq!(def.tag, "ssh h");
        assert_eq!(
            def.list_cmd,
            "awk '/^Host /{print $2}' ~/.ssh/config | jq -Rc '{title:.}'"
        );
        assert_eq!(def.refresh, 300);
        assert_eq!(def.prefix.as_deref(), Some("ssh"));
        assert_eq!(def.action.as_deref(), Some("ssh \"$ID\""));
        assert_eq!(def.preview_cmd.as_deref(), Some("ssh -G \"$ID\""));
        assert!(def.mix);
        assert_eq!(def.shell, "sh");
    }

    #[test]
    fn defaults_and_bad_values() {
        let (def, warnings) = parse("title=t\nlist_cmd=x\ntag=tmux\nshell=bash\n");
        let def = def.unwrap();
        assert!(warnings.is_empty());
        assert_eq!((def.refresh, def.mix, def.prefix), (0, false, None));
        assert_eq!((def.tag.as_str(), def.shell.as_str()), ("tmux", "bash"));
        assert_eq!(def.action, None);

        let (def, warnings) = parse("title=t\nlist_cmd=x\nrefresh=soon\nprefix=a b\n");
        let def = def.unwrap();
        assert_eq!((def.refresh, def.prefix), (0, None));
        assert_eq!(warnings.len(), 2, "{warnings:?}");

        let (def, warnings) = parse("title=t\n");
        assert!(def.is_none() && warnings.len() == 1);
        let (def, warnings) = parse("title=t\nlist_cmd=x\nenabled=false\n");
        assert!(def.is_none() && warnings.is_empty());
    }

    #[test]
    fn user_sources_override_and_prefixes_are_unique() {
        let dir = tempfile::tempdir().unwrap();
        let (data, user) = (dir.path().join("data"), dir.path().join("user"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(data.join("a.ini"), "title=A\nlist_cmd=x\nprefix=p\n").unwrap();
        std::fs::write(data.join("b.ini"), "title=B\nlist_cmd=x\nprefix=p\n").unwrap();
        std::fs::write(data.join("off.ini"), "title=Off\nlist_cmd=x\n").unwrap();
        std::fs::write(user.join("a.ini"), "title=Mine\nlist_cmd=y\nprefix=p\n").unwrap();
        std::fs::write(user.join("off.ini"), "enabled=false\n").unwrap();
        std::fs::write(user.join("notes.txt"), "title=x\nlist_cmd=x\n").unwrap();
        let mut warnings = Vec::new();
        let sources = load_sources(&[data, user], "sh", &mut warnings);
        let names: Vec<_> = sources.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(names, ["Mine", "B"]);
        assert_eq!(sources[0].prefix.as_deref(), Some("p"));
        assert_eq!(sources[1].prefix, None);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn parses_json_lines_and_counts_bad_ones() {
        let output = "{\"title\":\"staging-db\",\"description\":\"10.0.4.12\",\"id\":\"db\"}\n\
                      not json\n\
                      \n\
                      {\"title\":\"\"}\n\
                      {\"description\":\"no title\"}\n\
                      [1,2]\n\
                      {\"title\":\"Dash\",\"url\":\"https://x\",\"id\":7,\"extra\":true}\r\n\
                      {\"title\":\"proj\",\"path\":\"/w/proj\"}\n";
        let (items, skipped) = parse_output(output);
        assert_eq!(skipped, 4);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].description, "10.0.4.12");
        assert_eq!(items[0].id.as_deref(), Some("db"));
        assert_eq!(items[1].id.as_deref(), Some("7"));
        assert_eq!(items[1].url.as_deref(), Some("https://x"));
        assert_eq!(items[2].path.as_deref(), Some(Path::new("/w/proj")));
        assert_eq!(key("ssh", &items[0]), "source:ssh:db");
        assert_eq!(key("proj", &items[2]), "source:proj:proj");
    }

    #[test]
    fn home_is_expanded_in_paths() {
        let Some(home) = platform::home_dir() else {
            return;
        };
        let item = parse_line(r#"{"title":"x","path":"~/work"}"#).unwrap();
        assert_eq!(item.path, Some(home.join("work")));
    }

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn percent_variables_are_expanded_like_cmd() {
        let env = [("URL".to_owned(), "https://x".to_owned())];
        assert_eq!(
            expand_percent_vars(r#"start "" "%URL%""#, &env),
            r#"start "" "https://x""#
        );
        assert_eq!(
            expand_percent_vars("50% %NOPE% %URL", &env),
            "50% %NOPE% %URL"
        );
    }

    #[test]
    fn variables_are_expanded_for_the_command_line() {
        let env = env(&[
            ("ID", "staging db"),
            ("URL", "https://x/?a=1&b"),
            ("T", "it's"),
        ]);
        let x = |cmd| expand_vars(cmd, &env);
        assert_eq!(x(r#"ssh "$ID""#), "ssh 'staging db'");
        assert_eq!(x(r#"ssh "${ID}""#), "ssh 'staging db'");
        assert_eq!(x("ssh $ID -p 22"), "ssh 'staging db' -p 22");
        assert_eq!(x(r#"xdg-open "$URL""#), "xdg-open 'https://x/?a=1&b'");
        assert_eq!(x(r#"echo "user@$ID""#), r#"echo "user@staging db""#);
        assert_eq!(x("echo $T"), r"echo 'it'\''s'");
        // Single quotes, escapes, unknown and longer names stay
        assert_eq!(
            x("echo '$ID' \\$ID $HOME $IDX"),
            "echo '$ID' \\$ID $HOME $IDX"
        );
        assert_eq!(x(r#"a "$HOME" b"#), r#"a "$HOME" b"#);
        assert_eq!(
            x("tmux attach -t \"$ID\" # \u{e4}"),
            "tmux attach -t 'staging db' # \u{e4}"
        );
    }

    #[test]
    fn commands_carry_the_item() {
        let def = parse("title=t\nlist_cmd=x\naction=ssh \"$ID\"\n")
            .0
            .unwrap();
        let item = parse_line(r#"{"title":"Host A","url":"u"}"#).unwrap();
        let cmd = SourceCommand::new(&def, &item, def.action.as_deref().unwrap());
        assert_eq!(cmd.key, "source:ssh:Host A");
        assert_eq!(cmd.command_line(), "ssh 'Host A'");
        assert_eq!(cmd.value(), "u");
    }

    fn driver(defs: Vec<SourceDef>, cache: Option<PathBuf>) -> (Sources, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let notify: Notify = Arc::new(move || {
            let _ = lock(&tx).send(());
        });
        (Sources::new(defs, cache, notify), rx)
    }

    fn wait_loaded(sources: &Sources, rx: &mpsc::Receiver<()>, index: usize) -> SourceStatus {
        loop {
            let status = sources.status(index);
            if status.loaded && !status.running {
                return status;
            }
            rx.recv_timeout(Duration::from_secs(10)).expect("an update");
        }
    }

    fn def(list_cmd: &str, refresh: u64) -> SourceDef {
        let text = format!("title=T\nlist_cmd={list_cmd}\nrefresh={refresh}\n");
        parse_source(
            "t",
            &text,
            crate::config::Config::default().default_shell.as_str(),
            &mut Vec::new(),
        )
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn runs_a_source_end_to_end() {
        let list = r#"printf '%s\n' '{"title":"one","id":"1"}' 'garbage' '{"title":"two"}'"#;
        let (sources, rx) = driver(vec![def(list, 0)], None);
        sources.ensure(0);
        let status = wait_loaded(&sources, &rx, 0);
        assert_eq!(status.error, None);
        assert_eq!(status.skipped, 1);
        let titles: Vec<_> = status.items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["one", "two"]);
        assert!(sources.take_changed());

        // Fresh within the activation; a new activation runs it again
        sources.ensure(0);
        assert!(!sources.status(0).running);
        sources.activate();
        sources.ensure(0);
        assert!(sources.status(0).running);
        wait_loaded(&sources, &rx, 0);
    }

    #[cfg(unix)]
    #[test]
    fn failures_are_reported_not_fatal() {
        let (sources, rx) = driver(
            vec![def("echo broken >&2; exit 3", 0), def("exit 0", 0)],
            None,
        );
        sources.ensure(0);
        sources.ensure(1);
        let status = wait_loaded(&sources, &rx, 0);
        assert_eq!(status.error.as_deref(), Some("Source t: broken"));
        assert!(status.items.is_empty());
        let status = wait_loaded(&sources, &rx, 1);
        assert!(status.error.is_none() && status.items.is_empty());

        let mut missing = def("x", 0);
        missing.shell = "/nonexistent/khala-shell".into();
        let (sources, rx) = driver(vec![missing], None);
        sources.ensure(0);
        assert!(
            wait_loaded(&sources, &rx, 0)
                .error
                .unwrap()
                .contains("cannot run")
        );
    }

    #[cfg(unix)]
    #[test]
    fn lists_are_cached_for_refresh_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("runs");
        let list = format!(
            r#"echo x >> '{}'; printf '%s\n' '{{"title":"cached"}}'"#,
            counter.display()
        );
        let cache = Some(dir.path().join("cache"));
        for _ in 0..2 {
            let (sources, rx) = driver(vec![def(&list, 3600)], cache.clone());
            sources.ensure(0);
            let status = wait_loaded(&sources, &rx, 0);
            assert_eq!(status.items[0].title, "cached");
        }
        // The second khala read the cache instead of running the command
        assert_eq!(std::fs::read_to_string(&counter).unwrap(), "x\n");
        assert!(dir.path().join("cache/t.jsonl").is_file());
    }
}
