//! Git lens (experimental): the changes, recent commits and branches of a
//! repository, by running `git`, not by linking libgit2 (the same rule
//! `grep.rs` follows for rg).
//!
//! [`GitLens::refresh`] runs `git status --porcelain=v2 -z`, `git diff
//! --numstat` (staged and unstaged), `git log` and `git for-each-ref` on a
//! thread of its own and writes one [`GitUpdate`] into a slot, calling
//! `notify` after. A newer refresh makes older ones stale: their results are
//! dropped. The functions for one row's details ([`diff`], [`show`],
//! [`branch_log`]) run git synchronously; the TUI calls them from its
//! preview worker.
//!
//! Everything git prints with `-z` is NUL separated and unquoted, so paths
//! with spaces, quotes or newlines come through as they are.

use crate::platform::path_from_bytes;
use crate::ranker::Notify;
use crate::slot::LastWriterWins;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Changes beyond this aren't listed (an unignored build directory could
/// have thousands)
pub const MAX_CHANGES: usize = 2000;
/// Recent commits listed
pub const MAX_COMMITS: usize = 50;
/// Local branches listed, most recently committed to first
pub const MAX_BRANCHES: usize = 100;
/// Untracked files counted by lines, at most; the rest show no count
const MAX_COUNTED_UNTRACKED: usize = 200;
/// Untracked files larger than this aren't counted
const MAX_COUNTED_SIZE: u64 = 1024 * 1024;
/// Read at most this much of git's output for a preview
pub const MAX_OUTPUT: usize = 2 * 1024 * 1024;
/// Field separator in the `--format` strings: can't be in a subject line
const SEP: char = '\u{1f}';

/// One changed path of the working tree
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Relative to the repository root, as git prints it
    pub rel: PathBuf,
    /// Where a rename or copy came from, relative to the root
    pub orig: Option<PathBuf>,
    /// The index (staged) status letter, `.` for unchanged; `?` untracked
    pub index: char,
    /// The working tree (unstaged) status letter, `.` for unchanged
    pub worktree: char,
    /// Lines added and removed, staged and unstaged together. `None` for
    /// binary files, and untracked ones that weren't counted.
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

impl Change {
    pub fn is_untracked(&self) -> bool {
        self.index == '?'
    }

    /// Has changes in the index
    pub fn is_staged(&self) -> bool {
        !self.is_untracked() && self.index != '.'
    }

    /// Has changes in the working tree that aren't staged
    pub fn is_unstaged(&self) -> bool {
        self.is_untracked() || self.worktree != '.'
    }

    /// `M`, `A`, `??`, `MM`, `UU`, ...: like `git status --short`, but a
    /// side without changes is left out
    pub fn label(&self) -> String {
        match (self.index, self.worktree) {
            ('?', _) => "??".to_owned(),
            ('.', w) => w.to_string(),
            (i, '.') => i.to_string(),
            (i, w) => format!("{i}{w}"),
        }
    }
}

/// One commit of `git log`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    /// The abbreviated hash, as git abbreviates it
    pub short: String,
    pub author: String,
    /// Committer date, unix seconds
    pub time: i64,
    pub subject: String,
}

/// One local branch
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    /// It's checked out
    pub current: bool,
    pub short: String,
    /// Its tip's committer date, unix seconds
    pub time: i64,
    pub subject: String,
}

/// What `# branch.*` headers of porcelain v2 say
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeadInfo {
    /// The checked out branch; `None` when detached
    pub branch: Option<String>,
    /// Commits ahead of and behind the upstream, if there is one
    pub ahead_behind: Option<(u64, u64)>,
}

/// The repository as one refresh saw it
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitSnapshot {
    /// The top level of the working tree
    pub root: PathBuf,
    pub head: HeadInfo,
    pub changes: Vec<Change>,
    /// Stopped at [`MAX_CHANGES`]
    pub changes_capped: bool,
    pub commits: Vec<Commit>,
    pub branches: Vec<Branch>,
}

/// A refresh's result, sent to the UI
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitUpdate {
    /// Which refresh this is; the UI drops all but the latest
    pub generation: u64,
    /// What went wrong: not a repository, git missing, ...
    pub result: Result<GitSnapshot, String>,
}

/// Runs one refresh at a time (older ones finish, but are dropped)
pub struct GitLens {
    results: Arc<LastWriterWins<GitUpdate>>,
    notify: Notify,
    generation: Arc<AtomicU64>,
    program: PathBuf,
}

impl GitLens {
    pub fn new(results: Arc<LastWriterWins<GitUpdate>>, notify: Notify) -> Self {
        Self::with_program(results, notify, "git".into())
    }

    /// With another `git` binary (tests use a missing one)
    pub fn with_program(
        results: Arc<LastWriterWins<GitUpdate>>,
        notify: Notify,
        program: PathBuf,
    ) -> Self {
        Self {
            results,
            notify,
            generation: Arc::new(AtomicU64::new(0)),
            program,
        }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Looks at the repository containing `dir`, in the background. Returns
    /// the generation its update will carry.
    pub fn refresh(&self, dir: &Path) -> u64 {
        self.spawn(dir, None)
    }

    /// Stages `change` if it has unstaged changes, else unstages it, then
    /// refreshes. Returns the refresh's generation.
    pub fn toggle_stage(&self, root: &Path, change: &Change) -> u64 {
        self.spawn(root, Some(change.clone()))
    }

    fn spawn(&self, dir: &Path, stage: Option<Change>) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let current = Arc::clone(&self.generation);
        let results = Arc::clone(&self.results);
        let notify = Arc::clone(&self.notify);
        let program = self.program.clone();
        let dir = dir.to_path_buf();
        std::thread::Builder::new()
            .name("khala-git".into())
            .spawn(move || {
                let staged = match &stage {
                    Some(change) => toggle_stage(&program, &dir, change),
                    None => Ok(()),
                };
                let result = staged.and_then(|()| snapshot(&program, &dir));
                if current.load(Ordering::SeqCst) == generation {
                    results.write(GitUpdate { generation, result });
                    notify();
                }
            })
            .expect("spawn git thread");
        generation
    }
}

/// `git -C dir` with settings that keep the output parseable whatever the
/// user's config says, and that don't take the index lock (a background
/// `git status` mustn't break the user's own git commands)
fn git(program: &Path, dir: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotePath=false", "-c", "color.ui=false"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Runs `command`, returning at most `cap` bytes of its stdout and whether
/// there was more. A failure is git's first line of complaint.
fn run(mut command: Command, cap: usize) -> Result<(Vec<u8>, bool), String> {
    let mut child = command.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "git not found: is it installed?".to_owned()
        } else {
            format!("cannot run git: {e}")
        }
    })?;
    let mut out = Vec::new();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let _ = (&mut stdout).take(cap as u64 + 1).read_to_end(&mut out);
    let truncated = out.len() > cap;
    if truncated {
        out.truncate(cap);
        let _ = child.kill();
    }
    drop(stdout);
    let mut err = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut err);
    }
    let status = child.wait().map_err(|e| format!("git: {e}"))?;
    if !truncated && !status.success() {
        return Err(error_line(&err));
    }
    Ok((out, truncated))
}

/// The first line of git's stderr, without `fatal: ` and the like
fn error_line(stderr: &str) -> String {
    let line = stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("git failed");
    ["fatal: ", "error: "]
        .iter()
        .find_map(|p| line.strip_prefix(p))
        .unwrap_or(line)
        .to_owned()
}

/// Everything the lens lists, for the repository containing `dir`
pub fn snapshot(program: &Path, dir: &Path) -> Result<GitSnapshot, String> {
    let (top, _) = run(
        {
            let mut c = git(program, dir);
            c.args(["rev-parse", "--show-toplevel"]);
            c
        },
        64 * 1024,
    )?;
    let top = top.strip_suffix(b"\n").unwrap_or(&top);
    let top = top.strip_suffix(b"\r").unwrap_or(top);
    let root = path_from_bytes(top);

    let output = |args: &[&str], cap| {
        let mut c = git(program, &root);
        c.args(args);
        run(c, cap)
    };
    let (status, _) = output(
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
        ],
        16 * 1024 * 1024,
    )?;
    let (head, mut changes) = parse_status(&status);
    let changes_capped = changes.len() > MAX_CHANGES;
    changes.truncate(MAX_CHANGES);

    // Line counts: missing ones (an empty repository, ...) just aren't shown
    let mut counts: HashMap<PathBuf, LineCounts> = HashMap::new();
    for cached in [false, true] {
        let mut args = vec!["diff", "--numstat", "-z", "--no-ext-diff", "--no-color"];
        if cached {
            args.push("--cached");
        }
        if let Ok((out, _)) = output(&args, 16 * 1024 * 1024) {
            for (path, (a, r)) in parse_numstat(&out) {
                let entry = counts.entry(path).or_insert((Some(0), Some(0)));
                entry.0 = entry.0.zip(a).map(|(x, y)| x + y);
                entry.1 = entry.1.zip(r).map(|(x, y)| x + y);
            }
        }
    }
    let mut counted = 0;
    for change in &mut changes {
        if let Some(&(a, r)) = counts.get(&change.rel) {
            (change.added, change.removed) = (a, r);
        } else if change.is_untracked() && counted < MAX_COUNTED_UNTRACKED {
            counted += 1;
            change.added = count_lines(&root.join(&change.rel));
        }
    }

    // An empty repository has no log: not an error
    let commits = output(
        &[
            "log",
            "-z",
            &format!("-n{MAX_COMMITS}"),
            &format!("--format={LOG_FORMAT}"),
        ],
        4 * 1024 * 1024,
    )
    .map(|(out, _)| parse_log(&String::from_utf8_lossy(&out)))
    .unwrap_or_default();
    let branches = output(
        &[
            "for-each-ref",
            "--sort=-committerdate",
            &format!("--count={MAX_BRANCHES}"),
            "--format=%(HEAD)%1f%(refname:short)%1f%(objectname:short)%1f%(committerdate:unix)%1f%(subject)",
            "refs/heads/",
        ],
        4 * 1024 * 1024,
    )
    .map(|(out, _)| parse_branches(&String::from_utf8_lossy(&out)))
    .unwrap_or_default();

    Ok(GitSnapshot {
        root,
        head,
        changes,
        changes_capped,
        commits,
        branches,
    })
}

/// Lines of a text file; `None` for binary or large files
fn count_lines(path: &Path) -> Option<u64> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_COUNTED_SIZE {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count() as u64;
    let unterminated = u64::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
    Some(newlines + unterminated)
}

/// Stages a change with unstaged parts (`git add`, which also stages a
/// deletion), else unstages it (`git restore --staged`)
fn toggle_stage(program: &Path, root: &Path, change: &Change) -> Result<(), String> {
    let mut command = git(program, root);
    if change.is_unstaged() {
        command.args(["add", "--"]).arg(&change.rel);
    } else {
        command.args(["restore", "--staged", "--"]).arg(&change.rel);
        // A staged rename is undone on both sides
        if let Some(orig) = &change.orig {
            command.arg(orig);
        }
    }
    run(command, 64 * 1024).map(drop)
}

/// The diff of `change` as `git diff` prints it: the staged part with
/// `staged`, else the unstaged one. Also whether it was cut.
pub fn diff(
    program: &Path,
    root: &Path,
    change: &Change,
    staged: bool,
) -> Result<(String, bool), String> {
    let mut command = git(program, root);
    command.args(["diff", "--no-color", "--no-ext-diff"]);
    if staged {
        command.arg("--cached");
    }
    command.arg("--").arg(&change.rel);
    if let Some(orig) = &change.orig {
        command.arg(orig);
    }
    let (out, cut) = run(command, MAX_OUTPUT)?;
    Ok((String::from_utf8_lossy(&out).into_owned(), cut))
}

/// `git show --stat --patch` of a commit, and whether it was cut
pub fn show(program: &Path, root: &Path, hash: &str) -> Result<(String, bool), String> {
    let mut command = git(program, root);
    command
        .args(["show", "--no-color", "--no-ext-diff", "--stat", "--patch"])
        .arg(hash)
        .arg("--");
    let (out, cut) = run(command, MAX_OUTPUT)?;
    Ok((String::from_utf8_lossy(&out).into_owned(), cut))
}

/// The last `n` commits of a branch
pub fn branch_log(
    program: &Path,
    root: &Path,
    branch: &str,
    n: usize,
) -> Result<Vec<Commit>, String> {
    let mut command = git(program, root);
    command
        .args([
            "log",
            "-z",
            &format!("-n{n}"),
            &format!("--format={LOG_FORMAT}"),
        ])
        // A full ref: a branch named like a file or an option stays a branch
        .arg(format!("refs/heads/{branch}"))
        .arg("--");
    let (out, _) = run(command, MAX_OUTPUT)?;
    Ok(parse_log(&String::from_utf8_lossy(&out)))
}

/// Full hash, short hash, author, committer date, subject
const LOG_FORMAT: &str = "%H%x1f%h%x1f%an%x1f%ct%x1f%s";

/// The output of `git status --porcelain=v2 -z --branch`
pub fn parse_status(bytes: &[u8]) -> (HeadInfo, Vec<Change>) {
    let mut head = HeadInfo::default();
    let mut changes = Vec::new();
    let mut records = bytes.split(|&b| b == 0).filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let letters = |xy: &[u8]| {
            let mut chars = text(xy).chars().collect::<Vec<_>>().into_iter();
            (chars.next().unwrap_or('.'), chars.next().unwrap_or('.'))
        };
        match record[0] {
            b'#' => {
                let line = text(record);
                if let Some(name) = line.strip_prefix("# branch.head ") {
                    head.branch = (name != "(detached)").then(|| name.to_owned());
                } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
                    let mut it = ab
                        .split(' ')
                        .map(|n| n.trim_start_matches(['+', '-']).parse::<u64>().unwrap_or(0));
                    head.ahead_behind = Some((it.next().unwrap_or(0), it.next().unwrap_or(0)));
                }
            }
            // Ordinary: 8 fields, then the path
            b'1' => {
                let fields: Vec<&[u8]> = record.splitn(9, |&b| b == b' ').collect();
                if let [_, xy, .., path] = fields[..]
                    && fields.len() == 9
                {
                    let (index, worktree) = letters(xy);
                    changes.push(change(path, None, index, worktree));
                }
            }
            // Renamed or copied: 9 fields, the path, then the original
            // path as a record of its own
            b'2' => {
                let fields: Vec<&[u8]> = record.splitn(10, |&b| b == b' ').collect();
                let orig = records.next();
                if let [_, xy, .., path] = fields[..]
                    && fields.len() == 10
                {
                    let (index, worktree) = letters(xy);
                    changes.push(change(path, orig, index, worktree));
                }
            }
            // Unmerged: 10 fields, then the path
            b'u' => {
                let fields: Vec<&[u8]> = record.splitn(11, |&b| b == b' ').collect();
                if let [_, xy, .., path] = fields[..]
                    && fields.len() == 11
                {
                    let (index, worktree) = letters(xy);
                    changes.push(change(path, None, index, worktree));
                }
            }
            b'?' if record.len() > 2 => changes.push(change(&record[2..], None, '?', '?')),
            _ => {}
        }
    }
    (head, changes)
}

fn change(path: &[u8], orig: Option<&[u8]>, index: char, worktree: char) -> Change {
    Change {
        rel: path_from_bytes(path),
        orig: orig.map(path_from_bytes),
        index,
        worktree,
        added: None,
        removed: None,
    }
}

/// Lines added and removed, `None` for binary files
pub type LineCounts = (Option<u64>, Option<u64>);

/// The output of `git diff --numstat -z`: per path (the new one of a
/// rename), lines added and removed, `None` for binary files
pub fn parse_numstat(bytes: &[u8]) -> Vec<(PathBuf, LineCounts)> {
    let mut out = Vec::new();
    let mut records = bytes.split(|&b| b == 0);
    while let Some(record) = records.next() {
        let mut fields = record.splitn(3, |&b| b == b'\t');
        let (Some(added), Some(removed), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let number = |b: &[u8]| std::str::from_utf8(b).ok()?.parse::<u64>().ok();
        // A rename: an empty path, then the old and the new path
        let path = if path.is_empty() {
            let _old = records.next();
            match records.next() {
                Some(new) => new,
                None => continue,
            }
        } else {
            path
        };
        out.push((path_from_bytes(path), (number(added), number(removed))));
    }
    out
}

/// The output of `git log -z --format=`[`LOG_FORMAT`]
pub fn parse_log(text: &str) -> Vec<Commit> {
    text.split('\0')
        .filter_map(|record| {
            // Each record after the first may start with a newline
            let record = record.trim_start_matches('\n');
            let mut f = record.splitn(5, SEP);
            let (hash, short, author, time, subject) =
                (f.next()?, f.next()?, f.next()?, f.next()?, f.next()?);
            (!hash.is_empty()).then(|| Commit {
                hash: hash.to_owned(),
                short: short.to_owned(),
                author: author.to_owned(),
                time: time.trim().parse().unwrap_or(0),
                subject: subject.trim_end().to_owned(),
            })
        })
        .collect()
}

/// The output of the `for-each-ref` in [`snapshot`]: `*` for the current
/// branch, name, short hash, date, subject
pub fn parse_branches(text: &str) -> Vec<Branch> {
    text.lines()
        .filter_map(|line| {
            let mut f = line.splitn(5, SEP);
            let (head, name, short, time, subject) =
                (f.next()?, f.next()?, f.next()?, f.next()?, f.next()?);
            (!name.is_empty()).then(|| Branch {
                name: name.to_owned(),
                current: head == "*",
                short: short.to_owned(),
                time: time.trim().parse().unwrap_or(0),
                subject: subject.to_owned(),
            })
        })
        .collect()
}

/// How long ago, compactly: `now`, `5m`, `3h`, `2d`, `3w`, `4mo`, `2y`
pub fn short_age(seconds: i64) -> String {
    let s = seconds.max(0);
    const MIN: i64 = 60;
    const HOUR: i64 = 60 * MIN;
    const DAY: i64 = 24 * HOUR;
    match s {
        _ if s < MIN => "now".to_owned(),
        _ if s < HOUR => format!("{}m", s / MIN),
        _ if s < DAY => format!("{}h", s / HOUR),
        _ if s < 14 * DAY => format!("{}d", s / DAY),
        _ if s < 60 * DAY => format!("{}w", s / (7 * DAY)),
        _ if s < 365 * DAY => format!("{}mo", s / (30 * DAY)),
        _ => format!("{}y", s / (365 * DAY)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    #[test]
    fn parses_porcelain_v2() {
        let out = b"# branch.oid 1234abcd\0# branch.head main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 aaa bbb src/a b.rs\0\
1 A. N... 000000 100644 100644 000 ccc new.rs\0\
2 R. N... 100644 100644 100644 ddd eee R100 dir/new name.rs\0dir/old name.rs\0\
u UU N... 100644 100644 100644 100644 h1 h2 h3 conflict.rs\0\
? odd\nname.txt\0\
! ignored.o\0";
        let (head, changes) = parse_status(out);
        assert_eq!(head.branch.as_deref(), Some("main"));
        assert_eq!(head.ahead_behind, Some((2, 1)));
        let rels: Vec<_> = changes.iter().map(|c| c.rel.clone()).collect();
        assert_eq!(
            rels,
            [
                PathBuf::from("src/a b.rs"),
                "new.rs".into(),
                "dir/new name.rs".into(),
                "conflict.rs".into(),
                "odd\nname.txt".into(),
            ]
        );
        let labels: Vec<_> = changes.iter().map(Change::label).collect();
        assert_eq!(labels, ["M", "A", "R", "UU", "??"]);
        assert_eq!(changes[2].orig, Some("dir/old name.rs".into()));
        assert!(changes[0].is_unstaged() && !changes[0].is_staged());
        assert!(changes[1].is_staged() && !changes[1].is_unstaged());
        assert!(changes[4].is_untracked() && changes[4].is_unstaged());

        let (head, changes) = parse_status(b"# branch.head (detached)\0");
        assert_eq!(head, HeadInfo::default());
        assert!(changes.is_empty());
        // Garbage doesn't panic
        let _ = parse_status(b"1 .M\x002\x00?\x00u x\x00");
    }

    #[test]
    fn parses_numstat() {
        let out = b"3\t1\tsrc/a b.rs\0-\t-\tlogo.png\0\
5\t0\t\0old name.rs\0new\nname.rs\0";
        assert_eq!(
            parse_numstat(out),
            [
                (PathBuf::from("src/a b.rs"), (Some(3), Some(1))),
                ("logo.png".into(), (None, None)),
                ("new\nname.rs".into(), (Some(5), Some(0))),
            ]
        );
        assert!(parse_numstat(b"").is_empty());
    }

    #[test]
    fn parses_log_and_branches() {
        let log = "abc123\u{1f}abc\u{1f}Ann\u{1f}1700000000\u{1f}Fix: the thing\0\
\ndef456\u{1f}def\u{1f}Bob B\u{1f}1690000000\u{1f}Second \u{1f} odd\n\0";
        let commits = parse_log(log);
        assert_eq!(commits.len(), 2);
        assert_eq!(
            commits[0],
            Commit {
                hash: "abc123".into(),
                short: "abc".into(),
                author: "Ann".into(),
                time: 1_700_000_000,
                subject: "Fix: the thing".into(),
            }
        );
        assert_eq!(commits[1].subject, "Second \u{1f} odd");
        assert!(parse_log("").is_empty());

        let refs = " \u{1f}wip\u{1f}aaa\u{1f}1700000100\u{1f}WIP\n\
*\u{1f}main\u{1f}bbb\u{1f}1700000000\u{1f}Release\n";
        let branches = parse_branches(refs);
        assert_eq!(branches.len(), 2);
        assert_eq!(
            (branches[0].name.as_str(), branches[0].current),
            ("wip", false)
        );
        assert_eq!(
            (branches[1].name.as_str(), branches[1].current),
            ("main", true)
        );
        assert_eq!(branches[1].time, 1_700_000_000);
    }

    #[test]
    fn ages_and_errors() {
        assert_eq!(short_age(-5), "now");
        assert_eq!(short_age(59), "now");
        assert_eq!(short_age(5 * 60), "5m");
        assert_eq!(short_age(3 * 3600), "3h");
        assert_eq!(short_age(2 * 86_400), "2d");
        assert_eq!(short_age(21 * 86_400), "3w");
        assert_eq!(short_age(120 * 86_400), "4mo");
        assert_eq!(short_age(800 * 86_400), "2y");
        assert_eq!(
            error_line("\nfatal: not a git repository (or any of the parent directories): .git\n"),
            "not a git repository (or any of the parent directories): .git"
        );
        assert_eq!(error_line(""), "git failed");
    }

    fn driver(program: &str) -> (GitLens, Arc<LastWriterWins<GitUpdate>>, mpsc::Receiver<()>) {
        let slot = Arc::new(LastWriterWins::new());
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let notify: Notify = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let lens = GitLens::with_program(Arc::clone(&slot), notify, program.into());
        (lens, slot, rx)
    }

    fn wait(
        slot: &LastWriterWins<GitUpdate>,
        rx: &mpsc::Receiver<()>,
        generation: u64,
    ) -> GitUpdate {
        loop {
            rx.recv_timeout(Duration::from_secs(20)).expect("an update");
            if let Some(u) = slot.take()
                && u.generation == generation
            {
                return u;
            }
        }
    }

    #[test]
    fn missing_git_is_reported() {
        let (lens, slot, rx) = driver("/nonexistent/git");
        let generation = lens.refresh(Path::new("."));
        let u = wait(&slot, &rx, generation);
        assert!(u.result.unwrap_err().contains("git not found"));
    }

    #[test]
    fn not_a_repository_is_reported() {
        if Command::new("git").arg("--version").output().is_err() {
            eprintln!("git not installed, skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        // GIT_CEILING_DIRECTORIES keeps git from finding a repository the
        // temp directory happens to be in
        let mut command = git(Path::new("git"), dir.path());
        command
            .env("GIT_CEILING_DIRECTORIES", dir.path().parent().unwrap())
            .args(["rev-parse", "--show-toplevel"]);
        let err = run(command, 1024).unwrap_err();
        assert!(err.contains("not a git repository"), "{err}");
    }
}
