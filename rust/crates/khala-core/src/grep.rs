//! Content search by running ripgrep, not by reimplementing it.
//!
//! [`Grep::search`] starts `rg --json` for a query and streams its matches
//! into a slot, like the file ranker does with its results; `notify` is
//! called after each write. A new search kills the previous `rg`, so typing
//! restarts the search on every keystroke (rg is fast enough for that, as in
//! telescope's live grep). rg's own rules apply: `.gitignore`, hidden files,
//! binary files, smart case.

use crate::ranker::Notify;
use crate::slot::LastWriterWins;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Matches beyond this aren't collected: rg is stopped
pub const MAX_MATCHES: usize = 1000;
/// Matched lines are cut by rg beyond this many bytes
const MAX_COLUMNS: &str = "500";
/// How often to report while matches keep coming
const REPORT_INTERVAL: Duration = Duration::from_millis(50);

/// One matching line
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepMatch {
    pub path: PathBuf,
    /// 1-based
    pub line: u64,
    /// The line, without its line ending
    pub text: String,
    /// Byte ranges of the matches in `text`
    pub ranges: Vec<(usize, usize)>,
}

/// The state of a search, sent to the UI
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrepUpdate {
    /// The query these matches belong to; the UI drops updates for others
    pub query: String,
    pub matches: Vec<GrepMatch>,
    /// rg has finished (or was stopped at [`MAX_MATCHES`])
    pub done: bool,
    /// Stopped at [`MAX_MATCHES`]: there are more
    pub capped: bool,
    /// What went wrong: rg missing, a bad regex, ...
    pub error: Option<String>,
}

struct Running {
    generation: u64,
    child: Child,
}

/// Runs one search at a time
pub struct Grep {
    results: Arc<LastWriterWins<GrepUpdate>>,
    notify: Notify,
    running: Arc<Mutex<Option<Running>>>,
    generation: Arc<AtomicU64>,
    program: PathBuf,
}

impl Grep {
    pub fn new(results: Arc<LastWriterWins<GrepUpdate>>, notify: Notify) -> Self {
        Self::with_program(results, notify, "rg".into())
    }

    /// With another `rg` binary (tests use a missing one)
    pub fn with_program(
        results: Arc<LastWriterWins<GrepUpdate>>,
        notify: Notify,
        program: PathBuf,
    ) -> Self {
        Self {
            results,
            notify,
            running: Arc::new(Mutex::new(None)),
            generation: Arc::new(AtomicU64::new(0)),
            program,
        }
    }

    /// Searches the files below `roots` for `query` (a regex, smart case),
    /// stopping any search still running. An empty query just stops.
    pub fn search(&self, query: &str, roots: &[PathBuf]) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.stop_running();
        if query.is_empty() {
            self.publish(GrepUpdate {
                query: String::new(),
                done: true,
                ..GrepUpdate::default()
            });
            return;
        }
        let mut command = Command::new(&self.program);
        command
            .args(["--json", "--smart-case", "--max-columns", MAX_COLUMNS])
            .arg("--max-columns-preview")
            .arg("--regexp")
            .arg(query)
            .arg("--")
            .args(roots)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                self.publish(GrepUpdate {
                    query: query.to_owned(),
                    done: true,
                    error: Some(format!("cannot run {}: {e}", self.program.display())),
                    ..GrepUpdate::default()
                });
                return;
            }
        };
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        *lock(&self.running) = Some(Running { generation, child });

        let reader = Reader {
            query: query.to_owned(),
            generation,
            current: Arc::clone(&self.generation),
            running: Arc::clone(&self.running),
            results: Arc::clone(&self.results),
            notify: Arc::clone(&self.notify),
        };
        std::thread::Builder::new()
            .name("khala-grep".into())
            .spawn(move || reader.run(stdout, stderr))
            .expect("spawn grep reader");
    }

    /// Stops the search, if one is running
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.stop_running();
    }

    fn stop_running(&self) {
        if let Some(mut old) = lock(&self.running).take() {
            let _ = old.child.kill();
            let _ = old.child.wait();
        }
    }

    fn publish(&self, update: GrepUpdate) {
        self.results.write(update);
        (self.notify)();
    }
}

impl Drop for Grep {
    fn drop(&mut self) {
        self.stop();
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads one rg's output on its own thread
struct Reader {
    query: String,
    generation: u64,
    current: Arc<AtomicU64>,
    running: Arc<Mutex<Option<Running>>>,
    results: Arc<LastWriterWins<GrepUpdate>>,
    notify: Notify,
}

impl Reader {
    fn is_current(&self) -> bool {
        self.current.load(Ordering::SeqCst) == self.generation
    }

    fn run(self, stdout: ChildStdout, mut stderr: impl Read) {
        let mut update = GrepUpdate {
            query: self.query.clone(),
            ..GrepUpdate::default()
        };
        let mut last_report = Instant::now();
        let mut reported = 0;
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if !self.is_current() {
                return;
            }
            if let Some(m) = parse_match(&line) {
                update.matches.push(m);
            }
            if update.matches.len() >= MAX_MATCHES {
                update.capped = true;
                break;
            }
            // The first match at once, then at most every REPORT_INTERVAL
            if update.matches.len() > reported
                && (reported == 0 || last_report.elapsed() >= REPORT_INTERVAL)
            {
                reported = update.matches.len();
                last_report = Instant::now();
                self.publish(update.clone());
            }
        }

        // Finished, or stopped at the cap: reap rg if it's still ours
        let child = {
            let mut running = lock(&self.running);
            match running.as_ref() {
                Some(r) if r.generation == self.generation => running.take(),
                _ => None,
            }
        };
        let Some(Running { mut child, .. }) = child else {
            return;
        };
        if update.capped {
            let _ = child.kill();
        }
        let status = child.wait();
        let mut message = String::new();
        let _ = stderr.read_to_string(&mut message);
        // rg exits with 1 for no matches, 2 for errors
        if !update.capped
            && let Ok(status) = status
            && status.code() == Some(2)
            && update.matches.is_empty()
        {
            let message = message.lines().find(|l| !l.trim().is_empty());
            update.error = Some(message.unwrap_or("rg failed").trim().to_owned());
        }
        update.done = true;
        if self.is_current() {
            self.publish(update);
        }
    }

    fn publish(&self, update: GrepUpdate) {
        self.results.write(update);
        (self.notify)();
    }
}

/// A `match` message of `rg --json`, if `line` is one with a UTF-8 path
pub fn parse_match(line: &str) -> Option<GrepMatch> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("type")?.as_str()? != "match" {
        return None;
    }
    let data = v.get("data")?;
    // Non-UTF-8 paths and lines come as base64 `bytes`: skipped
    let path = data.get("path")?.get("text")?.as_str()?;
    let text = data.get("lines")?.get("text")?.as_str()?;
    let text = text.trim_end_matches(['\n', '\r']);
    let line = data.get("line_number")?.as_u64()?;
    let ranges = data
        .get("submatches")
        .and_then(Value::as_array)
        .map(|subs| {
            subs.iter()
                .filter_map(|s| {
                    let start = usize::try_from(s.get("start")?.as_u64()?).ok()?;
                    let end = usize::try_from(s.get("end")?.as_u64()?).ok()?;
                    (start <= end && end <= text.len()).then_some((start, end))
                })
                .collect()
        })
        .unwrap_or_default();
    Some(GrepMatch {
        path: Path::new(path).to_path_buf(),
        line,
        text: text.to_owned(),
        ranges,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn parses_rg_json_matches() {
        let line = r#"{"type":"match","data":{"path":{"text":"src/main.rs"},"lines":{"text":"fn main() {\n"},"line_number":431,"absolute_offset":15967,"submatches":[{"match":{"text":"fn main"},"start":0,"end":7}]}}"#;
        assert_eq!(
            parse_match(line),
            Some(GrepMatch {
                path: "src/main.rs".into(),
                line: 431,
                text: "fn main() {".into(),
                ranges: vec![(0, 7)],
            })
        );
        // Other messages, base64 paths and garbage are skipped
        assert_eq!(
            parse_match(r#"{"type":"begin","data":{"path":{"text":"a"}}}"#),
            None
        );
        let bytes = r#"{"type":"match","data":{"path":{"bytes":"/w=="},"lines":{"text":"x"},"line_number":1,"submatches":[]}}"#;
        assert_eq!(parse_match(bytes), None);
        assert_eq!(parse_match("not json"), None);
    }

    fn driver(
        program: Option<&str>,
    ) -> (Grep, Arc<LastWriterWins<GrepUpdate>>, mpsc::Receiver<()>) {
        let slot = Arc::new(LastWriterWins::new());
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let notify: Notify = Arc::new(move || {
            let _ = lock(&tx).send(());
        });
        let grep = match program {
            Some(p) => Grep::with_program(Arc::clone(&slot), notify, p.into()),
            None => Grep::new(Arc::clone(&slot), notify),
        };
        (grep, slot, rx)
    }

    /// Waits for the final update of `query`
    fn wait_done(
        slot: &LastWriterWins<GrepUpdate>,
        rx: &mpsc::Receiver<()>,
        query: &str,
    ) -> GrepUpdate {
        loop {
            rx.recv_timeout(Duration::from_secs(10)).expect("an update");
            if let Some(u) = slot.take()
                && u.query == query
                && u.done
            {
                return u;
            }
        }
    }

    fn have_rg() -> bool {
        Command::new("rg").arg("--version").output().is_ok()
    }

    #[test]
    fn searches_with_rg() {
        if !have_rg() {
            eprintln!("rg not installed, skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\nneedle here\nthree\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "no match\n").unwrap();
        let (grep, slot, rx) = driver(None);
        let roots = [dir.path().to_path_buf()];

        grep.search("needle", &roots);
        let u = wait_done(&slot, &rx, "needle");
        assert_eq!(u.error, None);
        assert_eq!(u.matches.len(), 1);
        let m = &u.matches[0];
        assert_eq!((m.path.file_name().unwrap(), m.line), ("a.txt".as_ref(), 2));
        assert_eq!(
            (m.text.as_str(), m.ranges.as_slice()),
            ("needle here", &[(0, 6)][..])
        );

        // No matches is not an error; a bad regex is
        grep.search("zzqx", &roots);
        let u = wait_done(&slot, &rx, "zzqx");
        assert!(u.matches.is_empty() && u.error.is_none(), "{u:?}");
        grep.search("(", &roots);
        let u = wait_done(&slot, &rx, "(");
        assert!(u.error.is_some(), "{u:?}");
    }

    #[test]
    fn stops_at_the_cap() {
        if !have_rg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("many.txt"), "hit\n".repeat(MAX_MATCHES * 3)).unwrap();
        let (grep, slot, rx) = driver(None);
        grep.search("hit", &[dir.path().to_path_buf()]);
        let u = wait_done(&slot, &rx, "hit");
        assert!(u.capped);
        assert_eq!(u.matches.len(), MAX_MATCHES);
    }

    #[test]
    fn missing_rg_is_reported() {
        let (grep, slot, rx) = driver(Some("/nonexistent/rg"));
        grep.search("x", &[".".into()]);
        let u = wait_done(&slot, &rx, "x");
        assert!(u.error.unwrap().contains("cannot run"));
    }
}
