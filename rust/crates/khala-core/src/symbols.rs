//! Symbol search: the definitions (functions, types, constants, fields...)
//! below the search roots, found by universal-ctags rather than by parsing
//! any language ourselves.
//!
//! [`SymbolIndex::start`] runs ctags once on a background thread, feeding it
//! the file list of `rg --files` so `.gitignore` applies like in content
//! search (without rg, ctags walks the roots itself, skipping the usual
//! build and VCS directories). The symbols are appended to a shared list in
//! batches while ctags runs; [`SymbolStatus`] updates (how many so far,
//! done, errors) go through a [`LastWriterWins`] slot and `notify`, like the
//! ranker's. The caller keeps the index for the session and ranks the names
//! with [`rank`] as the query changes.
//!
//! Only universal-ctags has JSON output; exuberant ctags (also installed as
//! `ctags` on some systems) is detected and reported, as is a missing ctags.

use crate::fuzzy;
use crate::ranker::Notify;
use crate::slot::LastWriterWins;
use serde_json::Value;
use std::cmp::Ordering as CmpOrdering;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Symbols beyond this aren't collected: ctags is stopped. A root like the
/// home directory would otherwise take minutes and gigabytes.
pub const MAX_SYMBOLS: usize = 500_000;
/// How often to report while symbols keep coming
const REPORT_INTERVAL: Duration = Duration::from_millis(100);
/// Symbols are handed to the shared list in batches this big (or at each
/// report), so the lock is rarely taken
const BATCH: usize = 4096;
/// Never worth indexing, even when there's no `.gitignore` saying so
const EXCLUDED_DIRS: [&str; 3] = ["target", "node_modules", ".git"];

/// What to tell someone without universal-ctags
const INSTALL_HINT: &str = "install universal-ctags (apt install universal-ctags, \
     dnf install ctags, pacman -S ctags, brew install universal-ctags)";

/// One definition, as ctags reports it
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    /// ctags' long kind name (`function`, `struct`, ...); `trait` for Rust
    /// interfaces. See [`kind_info`].
    pub kind: String,
    /// Shared between the symbols of one file
    pub path: Arc<Path>,
    /// 1-based
    pub line: u64,
    /// The enclosing class, impl, module... if ctags knows it
    pub scope: Option<String>,
}

/// The progress of indexing, sent to the UI
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolStatus {
    /// How many symbols are in the list so far
    pub count: usize,
    /// ctags has finished (or was stopped at [`MAX_SYMBOLS`])
    pub done: bool,
    /// Stopped at [`MAX_SYMBOLS`]: there are more
    pub capped: bool,
    /// ctags missing, not universal-ctags, failed...
    pub error: Option<String>,
}

/// How a kind ranks against the others: definitions people look for first
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum KindClass {
    /// Functions, methods
    Function,
    /// Structs, classes, enums, traits, type aliases
    Type,
    /// Constants, enumerators, macros, modules
    Constant,
    /// Fields, properties, variables and whatever else
    Member,
    /// Locals, parameters, labels (ctags only reports them when asked)
    Local,
}

impl KindClass {
    /// Functions and types tie; then constants, members, locals
    fn rank(self) -> u8 {
        match self {
            KindClass::Function | KindClass::Type => 0,
            KindClass::Constant => 1,
            KindClass::Member => 2,
            KindClass::Local => 3,
        }
    }
}

/// The short label shown for `kind` (at most [`KIND_LABEL_WIDTH`] columns)
/// and its class. Kinds this doesn't know keep their name, cut to fit.
pub fn kind_info(kind: &str) -> (&str, KindClass) {
    use KindClass::*;
    match kind {
        "function" | "func" | "subroutine" | "procedure" | "prototype" | "singletonMethod"
        | "fn" => ("fn", Function),
        "method" | "constructor" => ("method", Function),
        "struct" => ("struct", Type),
        "class" => ("class", Type),
        "union" => ("union", Type),
        "enum" => ("enum", Type),
        "trait" => ("trait", Type),
        "interface" | "protocol" => ("iface", Type),
        "typedef" | "type" | "alias" | "typeAlias" | "typealias" => ("type", Type),
        "implementation" | "impl" => ("impl", Type),
        "constant" | "const" | "enumerator" | "enumConstant" | "define" => ("const", Constant),
        "macro" => ("macro", Constant),
        "module" | "namespace" | "package" | "mod" => ("module", Constant),
        "field" | "member" | "property" | "attribute" => ("field", Member),
        "variable" | "var" | "global" | "externvar" => ("var", Member),
        "local" | "parameter" | "param" | "label" => ("local", Local),
        other => {
            let cut = other
                .char_indices()
                .nth(KIND_LABEL_WIDTH)
                .map_or(other.len(), |(i, _)| i);
            (&other[..cut], Member)
        }
    }
}

/// The widest label [`kind_info`] returns
pub const KIND_LABEL_WIDTH: usize = 6;

/// A `tag` line of `ctags --output-format=json`, if `line` is one with a
/// name, path and line number. Other lines (`ptag`, warnings) are skipped.
/// `last_path` is reused if the path is the same, as it is for all the tags
/// of one file.
pub fn parse_tag(line: &str, last_path: Option<&Arc<Path>>) -> Option<Symbol> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("_type")?.as_str()? != "tag" {
        return None;
    }
    let name = v.get("name")?.as_str()?;
    let path = v.get("path")?.as_str()?;
    let line = v.get("line")?.as_u64()?;
    if name.is_empty() || path.is_empty() {
        return None;
    }
    let mut kind = v.get("kind").and_then(Value::as_str).unwrap_or("?");
    // ctags calls Rust traits interfaces
    if kind == "interface" && v.get("language").and_then(Value::as_str) == Some("Rust") {
        kind = "trait";
    }
    let path = match last_path {
        Some(last) if last.as_os_str() == path => Arc::clone(last),
        _ => Arc::from(Path::new(path)),
    };
    Some(Symbol {
        name: name.to_owned(),
        kind: kind.to_owned(),
        path,
        line,
        scope: v.get("scope").and_then(Value::as_str).map(str::to_owned),
    })
}

/// How well a name matches: exact before prefix before fuzzy
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    Exact,
    Prefix,
    Fuzzy,
}

/// The symbols matching `query` (fuzzy, ASCII-case-insensitive), best
/// first, at most `limit` of them, and how many matched in all.
///
/// Order: exact names, then prefixes, then the other fuzzy matches; within
/// those, functions and types before constants before fields and locals;
/// then the fuzzy score, shorter names, and the order ctags found them in.
/// The empty query matches everything.
pub fn rank(symbols: &[Symbol], query: &str, limit: usize) -> (Vec<usize>, usize) {
    let query_lower = fuzzy::lowercase_query(query);
    let mut matches: Vec<(Tier, u8, f32, usize)> = symbols
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let name = s.name.as_bytes();
            let score = fuzzy::score(name, &query_lower)?;
            let tier = if query.is_empty() {
                Tier::Fuzzy
            } else if name.eq_ignore_ascii_case(&query_lower) {
                Tier::Exact
            } else if name.len() > query_lower.len()
                && name[..query_lower.len()].eq_ignore_ascii_case(&query_lower)
            {
                Tier::Prefix
            } else {
                Tier::Fuzzy
            };
            Some((tier, kind_info(&s.kind).1.rank(), score, i))
        })
        .collect();
    let total = matches.len();
    let order = |a: &(Tier, u8, f32, usize), b: &(Tier, u8, f32, usize)| -> CmpOrdering {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(b.2.total_cmp(&a.2))
            .then(symbols[a.3].name.len().cmp(&symbols[b.3].name.len()))
            .then(a.3.cmp(&b.3))
    };
    if limit == 0 {
        return (Vec::new(), total);
    }
    if matches.len() > limit {
        matches.select_nth_unstable_by(limit - 1, order);
        matches.truncate(limit);
    }
    matches.sort_unstable_by(order);
    (matches.into_iter().map(|m| m.3).collect(), total)
}

/// The programs to run; tests swap them for missing ones
#[derive(Debug, Clone)]
pub struct Programs {
    pub ctags: PathBuf,
    /// `None`: let ctags walk the roots itself
    pub rg: Option<PathBuf>,
}

impl Default for Programs {
    fn default() -> Self {
        Self {
            ctags: "ctags".into(),
            rg: Some("rg".into()),
        }
    }
}

/// The symbols below some roots, collected in the background
pub struct SymbolIndex {
    roots: Vec<PathBuf>,
    symbols: Arc<Mutex<Vec<Symbol>>>,
    status: Arc<LastWriterWins<SymbolStatus>>,
    stop: Arc<AtomicBool>,
    /// The running ctags and rg, so dropping the index can kill them
    children: Arc<Mutex<Vec<Child>>>,
}

impl SymbolIndex {
    /// Starts indexing `roots` with ctags (and rg for the file list).
    /// Returns at once; `notify` is called after each status update.
    pub fn start(roots: &[PathBuf], notify: Notify) -> Self {
        Self::start_with(roots, notify, Programs::default())
    }

    pub fn start_with(roots: &[PathBuf], notify: Notify, programs: Programs) -> Self {
        let index = Self {
            roots: roots.to_vec(),
            symbols: Arc::new(Mutex::new(Vec::new())),
            status: Arc::new(LastWriterWins::new()),
            stop: Arc::new(AtomicBool::new(false)),
            children: Arc::new(Mutex::new(Vec::new())),
        };
        let worker = Worker {
            roots: index.roots.clone(),
            programs,
            symbols: Arc::clone(&index.symbols),
            status: Arc::clone(&index.status),
            stop: Arc::clone(&index.stop),
            children: Arc::clone(&index.children),
            notify,
        };
        std::thread::Builder::new()
            .name("khala-ctags".into())
            .spawn(move || worker.run())
            .expect("spawn ctags worker");
        index
    }

    /// The roots this index is for
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The symbols found so far. Hold the guard briefly: the worker waits
    /// for it to add more.
    pub fn symbols(&self) -> MutexGuard<'_, Vec<Symbol>> {
        lock(&self.symbols)
    }

    /// The latest status update, if there was one since the last call
    pub fn take_status(&self) -> Option<SymbolStatus> {
        self.status.take()
    }
}

impl Drop for SymbolIndex {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for mut child in lock(&self.children).drain(..) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Checks that `ctags` is universal-ctags with JSON output, from its
/// `--version` text
pub fn check_version(ctags: &Path, version: &str) -> Result<(), String> {
    let name = ctags.display();
    if !version.contains("Universal Ctags") {
        let first = version.lines().next().unwrap_or("").trim();
        return Err(format!(
            "{name} is not universal-ctags ({first}); symbol search needs its JSON output: \
             {INSTALL_HINT}"
        ));
    }
    // Builds without libjansson list `-json` (or nothing) here
    if version.contains("compiled features") && !version.contains("+json") {
        return Err(format!(
            "{name} was built without JSON output; symbol search needs it: {INSTALL_HINT}"
        ));
    }
    Ok(())
}

/// Runs ctags on its own thread
struct Worker {
    roots: Vec<PathBuf>,
    programs: Programs,
    symbols: Arc<Mutex<Vec<Symbol>>>,
    status: Arc<LastWriterWins<SymbolStatus>>,
    stop: Arc<AtomicBool>,
    children: Arc<Mutex<Vec<Child>>>,
    notify: Notify,
}

impl Worker {
    fn run(self) {
        let mut status = SymbolStatus::default();
        if let Err(error) = self.collect(&mut status) {
            status.error = Some(error);
        }
        status.done = true;
        // Not after a drop: nobody is listening
        if !self.stop.load(Ordering::SeqCst) {
            self.publish(status);
        }
        for mut child in lock(&self.children).drain(..) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn publish(&self, status: SymbolStatus) {
        self.status.write(status);
        (self.notify)();
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Spawns `command` and registers it for killing; with its stdout
    fn spawn(&self, command: &mut Command) -> std::io::Result<std::process::ChildStdout> {
        let mut child = command.spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        lock(&self.children).push(child);
        Ok(stdout)
    }

    fn collect(&self, status: &mut SymbolStatus) -> Result<(), String> {
        let ctags = &self.programs.ctags;
        let version = Command::new(ctags)
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| {
                format!(
                    "cannot run {}: {e}; symbol search needs it: {INSTALL_HINT}",
                    ctags.display()
                )
            })?;
        check_version(ctags, &String::from_utf8_lossy(&version.stdout))?;

        // The file list from rg, so .gitignore applies; else ctags walks
        let file_list = self.programs.rg.as_ref().and_then(|rg| {
            let mut command = Command::new(rg);
            command.arg("--files");
            for dir in EXCLUDED_DIRS {
                command.arg("--glob").arg(format!("!{dir}/"));
            }
            command
                .arg("--")
                .args(&self.roots)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            self.spawn(&mut command).ok()
        });
        let mut command = Command::new(ctags);
        command.args(["--output-format=json", "--fields=+nKl", "-f", "-"]);
        match file_list {
            Some(files) => {
                command.args(["-L", "-"]).stdin(Stdio::from(files));
            }
            None => {
                command.arg("-R");
                for dir in EXCLUDED_DIRS {
                    command.arg(format!("--exclude={dir}"));
                }
                // ctags has no `--` to end its options, so a root that
                // looks like one is passed as `./-root`
                let roots = self.roots.iter().map(|root| {
                    if root.as_os_str().to_string_lossy().starts_with('-') {
                        Path::new(".").join(root)
                    } else {
                        root.clone()
                    }
                });
                command.args(roots).stdin(Stdio::null());
            }
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|e| format!("cannot run {}: {e}", ctags.display()))?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        lock(&self.children).push(child);
        // Drained on the side so a chatty ctags can't block on a full pipe
        let stderr = std::thread::spawn(move || first_error_line(stderr));

        let mut batch: Vec<Symbol> = Vec::with_capacity(BATCH);
        let mut last_report = Instant::now();
        let mut last_path: Option<Arc<Path>> = None;
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if self.stopped() {
                return Ok(());
            }
            if let Some(symbol) = parse_tag(&line, last_path.as_ref()) {
                last_path = Some(Arc::clone(&symbol.path));
                batch.push(symbol);
                status.count += 1;
            }
            if status.count >= MAX_SYMBOLS {
                status.capped = true;
                break;
            }
            if batch.len() >= BATCH
                || (!batch.is_empty() && last_report.elapsed() >= REPORT_INTERVAL)
            {
                lock(&self.symbols).append(&mut batch);
                if last_report.elapsed() >= REPORT_INTERVAL {
                    last_report = Instant::now();
                    self.publish(status.clone());
                }
            }
        }
        lock(&self.symbols).append(&mut batch);
        if status.capped {
            return Ok(());
        }

        // ctags' exit status: the last child registered
        let exit = lock(&self.children).pop().map(|mut child| child.wait());
        let message = stderr.join().ok().flatten();
        match exit {
            Some(Ok(s)) if !s.success() && status.count == 0 => Err(format!(
                "ctags failed: {}",
                message.unwrap_or_else(|| s.to_string())
            )),
            _ => Ok(()),
        }
    }
}

/// The first non-empty line ctags wrote to stderr
fn first_error_line(mut stderr: impl Read) -> Option<String> {
    let mut text = String::new();
    let _ = stderr.read_to_string(&mut text);
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_owned)
}

/// A regex for content search that finds `name` as a whole word: escaped,
/// with `\b` on each end that is a word character (a `\b` next to `$` in
/// `$scope` would never match)
pub fn usages_regex(name: &str) -> String {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut out = String::new();
    if word(name.chars().next()) {
        out.push_str(r"\b");
    }
    for c in name.chars() {
        if r"\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    if word(name.chars().last()) {
        out.push_str(r"\b");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn symbol(name: &str, kind: &str) -> Symbol {
        Symbol {
            name: name.into(),
            kind: kind.into(),
            path: Arc::from(Path::new("/r/a.rs")),
            line: 1,
            scope: None,
        }
    }

    #[test]
    fn parses_ctags_json_tags() {
        let line = r#"{"_type": "tag", "name": "Previewer", "path": "/r/src/preview.rs", "pattern": "/^pub struct Previewer {$/", "language": "Rust", "line": 44, "kind": "struct"}"#;
        let s = parse_tag(line, None).unwrap();
        assert_eq!(
            (s.name.as_str(), s.kind.as_str(), s.line, s.scope.as_deref()),
            ("Previewer", "struct", 44, None)
        );
        assert_eq!(&*s.path, Path::new("/r/src/preview.rs"));

        // Scope; the path is shared with the previous tag of the file
        let method = r#"{"_type": "tag", "name": "new", "path": "/r/src/preview.rs", "pattern": "/^    pub fn new() -> Self {$/", "language": "Rust", "line": 49, "kind": "method", "scope": "Previewer", "scopeKind": "implementation"}"#;
        let m = parse_tag(method, Some(&s.path)).unwrap();
        assert_eq!(m.scope.as_deref(), Some("Previewer"));
        assert!(Arc::ptr_eq(&m.path, &s.path));

        // Rust interfaces are traits; other languages' aren't
        let tr = r#"{"_type": "tag", "name": "Foo", "path": "a.rs", "language": "Rust", "line": 4, "kind": "interface"}"#;
        assert_eq!(parse_tag(tr, None).unwrap().kind, "trait");
        let iface = r#"{"_type": "tag", "name": "Foo", "path": "a.go", "language": "Go", "line": 4, "kind": "interface"}"#;
        assert_eq!(parse_tag(iface, None).unwrap().kind, "interface");

        // Odd kinds are kept; a missing kind is `?`
        let odd = r#"{"_type": "tag", "name": "h1", "path": "a.md", "line": 1, "kind": "chapter"}"#;
        assert_eq!(parse_tag(odd, None).unwrap().kind, "chapter");
        let no_kind = r#"{"_type": "tag", "name": "x", "path": "a.c", "line": 2}"#;
        assert_eq!(parse_tag(no_kind, None).unwrap().kind, "?");

        // Pseudo tags, tags without a line or name, and garbage are skipped
        let ptag = r#"{"_type": "ptag", "name": "JSON_OUTPUT_VERSION", "path": "0.0", "pattern": "in development"}"#;
        assert_eq!(parse_tag(ptag, None), None);
        let no_line = r#"{"_type": "tag", "name": "x", "path": "a.c", "kind": "macro"}"#;
        assert_eq!(parse_tag(no_line, None), None);
        let no_name = r#"{"_type": "tag", "path": "a.c", "line": 3}"#;
        assert_eq!(parse_tag(no_name, None), None);
        assert_eq!(parse_tag("ctags: Warning: something", None), None);
        assert_eq!(parse_tag("", None), None);
    }

    #[test]
    fn kinds_get_short_labels_and_classes() {
        assert_eq!(kind_info("function"), ("fn", KindClass::Function));
        assert_eq!(kind_info("struct"), ("struct", KindClass::Type));
        assert_eq!(kind_info("enumerator"), ("const", KindClass::Constant));
        assert_eq!(kind_info("member"), ("field", KindClass::Member));
        assert_eq!(kind_info("parameter"), ("local", KindClass::Local));
        // Unknown kinds keep their name, cut to the label width
        assert_eq!(kind_info("chapter"), ("chapte", KindClass::Member));
        assert_eq!(kind_info("?"), ("?", KindClass::Member));
        assert_eq!(kind_info("überlänge"), ("überlä", KindClass::Member));
    }

    #[test]
    fn ranks_exact_then_prefix_then_fuzzy_and_kinds() {
        let symbols = vec![
            symbol("max_preview_scroll", "function"),
            symbol("preview_hit", "field"),
            symbol("Preview", "struct"),
            symbol("preview_rows", "function"),
            symbol("PREVIEW_MIN_WIDTH", "constant"),
            symbol("preview", "field"),
            symbol("Previewer", "struct"),
            symbol("unrelated", "function"),
        ];
        let names = |q: &str| {
            let (order, total) = rank(&symbols, q, 100);
            let names: Vec<&str> = order.iter().map(|&i| symbols[i].name.as_str()).collect();
            (names, total)
        };
        let (order, total) = names("preview");
        assert_eq!(total, 7);
        assert_eq!(
            order,
            [
                // Exact (case-insensitive): the type before the field
                "Preview",
                "preview",
                // Prefixes: functions/types, constants, fields
                "Previewer",
                "preview_rows",
                "PREVIEW_MIN_WIDTH",
                "preview_hit",
                // Fuzzy
                "max_preview_scroll",
            ]
        );

        // The limit keeps the best; the total counts all
        let (order, total) = rank(&symbols, "preview", 2);
        assert_eq!(total, 7);
        assert_eq!(order.len(), 2);
        assert_eq!(symbols[order[0]].name, "Preview");
        // The empty query lists everything, definitions first
        let (order, total) = names("");
        assert_eq!(total, symbols.len());
        assert_eq!(order[0], "Preview");
        assert_eq!(names("zzz").1, 0);
    }

    #[test]
    fn usages_regex_escapes_and_bounds_words() {
        assert_eq!(usages_regex("Previewer"), r"\bPreviewer\b");
        assert_eq!(usages_regex("operator+"), r"\boperator\+");
        assert_eq!(usages_regex("$scope"), r"\$scope\b");
        assert_eq!(usages_regex("a.b"), r"\ba\.b\b");
    }

    #[test]
    fn version_check() {
        let ctags = Path::new("ctags");
        let universal = "Universal Ctags 6.1.0, Copyright (C) 2015-2023 Universal Ctags Team\n\
                         Optional compiled features: +wildcards, +regex, +iconv, +option-directory, +xpath, +json, +interactive";
        assert_eq!(check_version(ctags, universal), Ok(()));
        let exuberant = "Exuberant Ctags 5.9~svn20110310, Copyright (C) 1996-2009 Darren Hiebert";
        let e = check_version(ctags, exuberant).unwrap_err();
        assert!(
            e.contains("not universal-ctags") && e.contains("Exuberant"),
            "{e}"
        );
        assert!(e.contains("apt install universal-ctags"), "{e}");
        let no_json = "Universal Ctags 5.9.0\nOptional compiled features: +wildcards, +regex";
        assert!(
            check_version(ctags, no_json)
                .unwrap_err()
                .contains("without JSON")
        );
    }

    fn wait_done(index: &SymbolIndex, rx: &mpsc::Receiver<()>) -> SymbolStatus {
        loop {
            rx.recv_timeout(Duration::from_secs(30)).expect("an update");
            if let Some(s) = index.take_status()
                && s.done
            {
                return s;
            }
        }
    }

    fn notifier() -> (Notify, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        (
            Arc::new(move || {
                let _ = lock(&tx).send(());
            }),
            rx,
        )
    }

    #[test]
    fn missing_ctags_is_reported_with_how_to_install() {
        let (notify, rx) = notifier();
        let programs = Programs {
            ctags: "/nonexistent/ctags".into(),
            rg: None,
        };
        let index = SymbolIndex::start_with(&[".".into()], notify, programs);
        let s = wait_done(&index, &rx);
        let e = s.error.unwrap();
        assert!(
            e.contains("cannot run") && e.contains("universal-ctags"),
            "{e}"
        );
        assert!(index.symbols().is_empty());
    }

    fn have_universal_ctags() -> bool {
        Command::new("ctags")
            .arg("--version")
            .output()
            .is_ok_and(|o| {
                check_version(Path::new("ctags"), &String::from_utf8_lossy(&o.stdout)).is_ok()
            })
    }

    #[test]
    fn indexes_a_directory_with_ctags() {
        if !have_universal_ctags() {
            eprintln!("universal-ctags not installed, skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(
            root.join("lib.rs"),
            "pub struct Previewer {\n    shared: u32,\n}\n\npub fn preview_rows() -> usize {\n    0\n}\n",
        )
        .unwrap();
        // Never indexed, with or without rg
        std::fs::create_dir(root.join("target")).unwrap();
        std::fs::write(root.join("target/gen.rs"), "pub fn generated() {}\n").unwrap();

        for rg in [Some("rg".into()), None] {
            let (notify, rx) = notifier();
            let programs = Programs {
                ctags: "ctags".into(),
                rg,
            };
            let index = SymbolIndex::start_with(std::slice::from_ref(&root), notify, programs);
            let status = wait_done(&index, &rx);
            assert_eq!(status.error, None);
            let symbols = index.symbols();
            assert_eq!(status.count, symbols.len());
            let find = |name: &str| symbols.iter().find(|s| s.name == name);
            let s = find("Previewer").expect("the struct");
            assert_eq!((s.kind.as_str(), s.line), ("struct", 1));
            assert_eq!(&*s.path, root.join("lib.rs"));
            assert_eq!(find("preview_rows").map(|s| s.line), Some(5));
            assert!(find("generated").is_none(), "target/ is excluded");
        }
    }
}
