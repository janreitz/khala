//! Frecency: remember what the user picks and rank it higher next time.
//!
//! The pick log counts how often (and records when last) each item was
//! picked: opened, inserted, cd'd to, edited, run. Items are identified by a
//! string key, so every kind of result can take part: files and directories
//! by their absolute path ([`file_key`]), applications ([`app_key`]),
//! commands ([`command_key`]) and custom sources ([`source_key`]).
//!
//! The score works like zoxide's: the pick count, weighted by how recent the
//! last pick was ([`decay`]). Ranking adds a bounded [`boost`] derived from it
//! to the fuzzy score, so a frequently used file wins among similar matches
//! while a much better text match still comes first.
//!
//! The log is a plain-text file next to the query history
//! ([`default_path`]), one entry per line: `rank \t last_used \t key`, with
//! the rank a decimal number and the time in Unix seconds. Unreadable lines
//! are skipped and a missing or unreadable file is an empty log, so a
//! corrupt file costs the remembered picks, never a failure.
//!
//! Several khala processes (the GUI and a TUI) may share the file. Each
//! change re-reads the file, applies itself and writes a temporary file that
//! is renamed over the old one ([`record_in_file`], [`forget_in_file`]), so
//! a reader never sees a half-written file and picks of another process are
//! only lost if two of them write within the same moment.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Once the ranks add up to more than this, all of them are scaled down
/// and the ones that drop below 1 are forgotten (zoxide's `_ZO_MAXAGE`).
/// Bounds the file size and lets old habits fade.
pub const MAX_TOTAL_RANK: f64 = 5000.0;

/// At most this many entries are kept; the lowest scoring go first.
pub const MAX_ENTRIES: usize = 1000;

/// The largest boost a pick can add to a fuzzy score. A filename-prefix
/// match scores about 30 to 60, the bonus for an exact stem (`conf` in
/// `conf.js`) is 20: a habit can beat that, a match in the filename versus
/// one scattered over the directories still wins.
pub const MAX_BOOST: f32 = 30.0;

/// Scales the logarithm of the frecency into fuzzy score units: one pick in
/// the last hour adds about 13, ten today about 24.
const BOOST_SCALE: f64 = 8.0;

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;

const HEADER: &str = "# khala pick log: rank, last used (unix seconds), key; tab separated";

/// How often and when an item was picked
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Entry {
    /// The pick count, scaled down when the log ages
    pub rank: f64,
    /// Unix seconds of the last pick
    pub last_used: i64,
}

impl Entry {
    /// The rank weighted by recency, see [`decay`]
    pub fn frecency(&self, now: i64) -> f64 {
        self.rank * decay(now - self.last_used)
    }
}

/// zoxide's recency weights for a last pick `age_secs` ago. A pick "in the
/// future" (the clock went back) counts as just now.
pub fn decay(age_secs: i64) -> f64 {
    match age_secs {
        ..HOUR => 4.0,
        HOUR..DAY => 2.0,
        DAY..WEEK => 0.5,
        _ => 0.25,
    }
}

/// What a frecency adds to a fuzzy score: grows with its logarithm (the
/// 40th pick matters less than the 2nd), at most [`MAX_BOOST`].
pub fn boost(frecency: f64) -> f32 {
    if frecency <= 0.0 {
        return 0.0;
    }
    ((BOOST_SCALE * frecency.ln_1p()) as f32).min(MAX_BOOST)
}

/// The key of a file or directory: its path, which should be absolute. `None`
/// for paths that aren't valid UTF-8 (they aren't remembered) and for ones
/// with line breaks (they can't be stored in the log).
pub fn file_key(path: &Path) -> Option<String> {
    path.to_str().filter(|s| valid_key(s)).map(str::to_owned)
}

/// The key of a desktop application, by its name
pub fn app_key(name: &str) -> String {
    format!("app:{name}")
}

/// The key of a utility command (`>`), by its title
pub fn command_key(title: &str) -> String {
    format!("command:{title}")
}

/// The key of an item from a custom source, by the source's name and the
/// item's id within it
pub fn source_key(source: &str, id: &str) -> String {
    format!("source:{source}:{id}")
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && !key.contains(['\n', '\r'])
}

/// `pick_log.txt` in the user data dir, next to the query history
pub fn default_path() -> PathBuf {
    crate::platform::history_path().with_file_name("pick_log.txt")
}

/// Unix seconds now
pub fn now() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// The remembered picks
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PickLog {
    entries: HashMap<String, Entry>,
}

impl PickLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, key: &str) -> Option<Entry> {
        self.entries.get(key).copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Entry)> {
        self.entries.iter().map(|(k, e)| (k.as_str(), *e))
    }

    /// Counts a pick of `key` at `now`, then ages the log if it grew too
    /// large. Keys with line breaks are ignored.
    pub fn record(&mut self, key: &str, now: i64) {
        if !valid_key(key) {
            return;
        }
        let entry = self.entries.entry(key.to_owned()).or_insert(Entry {
            rank: 0.0,
            last_used: now,
        });
        entry.rank += 1.0;
        entry.last_used = entry.last_used.max(now);
        self.age(now);
    }

    /// Removes `key`; whether it was there
    pub fn forget(&mut self, key: &str) -> bool {
        self.entries.remove(key).is_some()
    }

    /// Keeps the log bounded, like zoxide: when the ranks add up to more
    /// than [`MAX_TOTAL_RANK`], all are scaled to 90% of it and those below
    /// 1 are dropped; beyond [`MAX_ENTRIES`] the lowest frecencies go.
    fn age(&mut self, now: i64) {
        let total: f64 = self.entries.values().map(|e| e.rank).sum();
        if total > MAX_TOTAL_RANK {
            let factor = 0.9 * MAX_TOTAL_RANK / total;
            self.entries.retain(|_, e| {
                e.rank *= factor;
                e.rank >= 1.0
            });
        }
        if self.entries.len() > MAX_ENTRIES {
            // Lowest frecency first, then least recently used
            let mut by_score: Vec<(f64, i64, String)> = self
                .entries
                .iter()
                .map(|(k, e)| (e.frecency(now), e.last_used, k.clone()))
                .collect();
            by_score.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            let excess = self.entries.len() - MAX_ENTRIES;
            for (_, _, key) in by_score.into_iter().take(excess) {
                self.entries.remove(&key);
            }
        }
    }

    /// Reads the log; a missing or unreadable file is an empty log, bad
    /// lines are skipped.
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        Self::parse(&String::from_utf8_lossy(&bytes))
    }

    fn parse(text: &str) -> Self {
        let mut entries = HashMap::new();
        for line in text.lines() {
            if line.starts_with('#') {
                continue;
            }
            let mut fields = line.splitn(3, '\t');
            let (Some(rank), Some(last_used), Some(key)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let (Ok(rank), Ok(last_used)) = (rank.parse::<f64>(), last_used.parse::<i64>()) else {
                continue;
            };
            if !rank.is_finite() || rank <= 0.0 || !valid_key(key) {
                continue;
            }
            entries.insert(key.to_owned(), Entry { rank, last_used });
        }
        Self { entries }
    }

    /// The file contents, most recent first for a human reader
    fn serialize(&self) -> String {
        let mut sorted: Vec<(&String, &Entry)> = self.entries.iter().collect();
        sorted.sort_by(|a, b| b.1.last_used.cmp(&a.1.last_used).then_with(|| a.0.cmp(b.0)));
        let mut out = String::from(HEADER);
        out.push('\n');
        for (key, e) in sorted {
            out.push_str(&format!("{}\t{}\t{key}\n", e.rank, e.last_used));
        }
        out
    }

    /// Writes the log to a temporary file next to `path` and renames it
    /// over `path`, creating the parent directory. Readers see the old or
    /// the new file, never a part of it.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(dir) = dir {
            std::fs::create_dir_all(dir)?;
        }
        let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
        tmp_name.push(format!(".{}.tmp", std::process::id()));
        let tmp = path.with_file_name(tmp_name);
        let result = (|| {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(self.serialize().as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// The boosts for ranking at `now`; `None` for an empty log, so ranking
    /// without picks runs exactly as without frecency.
    pub fn boosts(&self, now: i64) -> Option<Boosts> {
        Boosts::new(
            self.entries
                .iter()
                .map(|(k, e)| (k.as_bytes(), boost(e.frecency(now)))),
        )
    }
}

/// Counts a pick of `key` in the log file at `path`: reads the current file
/// (another process may have changed it), records, saves. Returns the new
/// log, also if saving failed (with the error).
pub fn record_in_file(path: &Path, key: &str, now: i64) -> (PickLog, std::io::Result<()>) {
    let mut log = PickLog::load(path);
    log.record(key, now);
    let saved = log.save(path);
    (log, saved)
}

/// Removes `key` from the log file at `path`, like [`record_in_file`]
pub fn forget_in_file(path: &Path, key: &str) -> (PickLog, std::io::Result<()>) {
    let mut log = PickLog::load(path);
    let saved = if log.forget(key) {
        log.save(path)
    } else {
        Ok(())
    };
    (log, saved)
}

/// Bits in [`Boosts`]' prefilter: 8 KiB, fits the L1 cache
const FILTER_BITS: usize = 1 << 16;

/// The boost per key, prepared for the ranker's hot loop.
///
/// The streaming ranker asks for every match, often a million paths.
/// Hashing each path into a `HashMap` would cost about as much as scoring
/// it, so a Bloom filter over the key's length and last 16 bytes answers
/// first: two bit tests reject almost every path (about 1 in 1000 passes
/// with 1000 entries), only the rest are looked up.
#[derive(Clone)]
pub struct Boosts {
    map: HashMap<Box<[u8]>, f32>,
    filter: Box<[u64]>,
}

impl std::fmt::Debug for Boosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Boosts")
            .field("entries", &self.map.len())
            .finish()
    }
}

/// Two filter bit positions for `key`, from its length and last 16 bytes
/// (the end of a path differs most: many paths share a prefix)
#[inline(always)]
fn filter_bits(key: &[u8]) -> (usize, usize) {
    let n = key.len();
    let tail = &key[n.saturating_sub(16)..];
    let mut buf = [0u8; 16];
    buf[..tail.len()].copy_from_slice(tail);
    let lo = u64::from_le_bytes(buf[..8].try_into().expect("8 bytes"));
    let hi = u64::from_le_bytes(buf[8..].try_into().expect("8 bytes"));
    let h = (lo.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ hi ^ (n as u64).rotate_left(40))
        .wrapping_mul(0xbf58_476d_1ce4_e5b9);
    ((h >> 48) as usize, ((h >> 32) & 0xffff) as usize)
}

impl Boosts {
    /// `None` if no key has a positive boost
    pub fn new<'a>(boosts: impl IntoIterator<Item = (&'a [u8], f32)>) -> Option<Self> {
        let mut map = HashMap::new();
        let mut filter = vec![0u64; FILTER_BITS / 64].into_boxed_slice();
        for (key, b) in boosts {
            if b > 0.0 {
                let (i, j) = filter_bits(key);
                filter[i / 64] |= 1 << (i % 64);
                filter[j / 64] |= 1 << (j % 64);
                map.insert(Box::from(key), b);
            }
        }
        (!map.is_empty()).then_some(Self { map, filter })
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// The boost for `key`, if it was picked
    #[inline]
    pub fn get(&self, key: &[u8]) -> Option<f32> {
        let (i, j) = filter_bits(key);
        if self.filter[i / 64] & (1 << (i % 64)) == 0 || self.filter[j / 64] & (1 << (j % 64)) == 0
        {
            return None;
        }
        self.map.get(key).copied()
    }

    /// `score` plus the boost for `key`. Unchanged (bit for bit) if `key`
    /// wasn't picked.
    #[inline]
    pub fn apply(&self, key: &[u8], score: f32) -> f32 {
        match self.get(key) {
            Some(b) => score + b,
            None => score,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000;

    #[test]
    fn decay_steps() {
        assert_eq!(decay(-5), 4.0);
        assert_eq!(decay(0), 4.0);
        assert_eq!(decay(HOUR - 1), 4.0);
        assert_eq!(decay(HOUR), 2.0);
        assert_eq!(decay(DAY - 1), 2.0);
        assert_eq!(decay(DAY), 0.5);
        assert_eq!(decay(WEEK), 0.25);
        assert_eq!(decay(100 * WEEK), 0.25);
        let e = Entry {
            rank: 3.0,
            last_used: NOW - 2 * HOUR,
        };
        assert_eq!(e.frecency(NOW), 6.0);
    }

    #[test]
    fn boost_grows_slowly_and_is_capped() {
        assert_eq!(boost(0.0), 0.0);
        assert_eq!(boost(-1.0), 0.0);
        let one_now = boost(4.0);
        assert!((12.0..14.0).contains(&one_now), "{one_now}");
        assert!(boost(0.25) < boost(1.0));
        assert!(boost(1.0) < one_now);
        assert!(boost(20.0) > one_now);
        assert_eq!(boost(1e9), MAX_BOOST);
    }

    #[test]
    fn record_counts_and_keeps_the_latest_time() {
        let mut log = PickLog::new();
        log.record("/a", NOW - 10);
        log.record("/a", NOW);
        log.record("/a", NOW - 100); // an older clock doesn't move it back
        log.record("app:Firefox", NOW);
        log.record("bad\nkey", NOW);
        log.record("", NOW);
        assert_eq!(log.len(), 2);
        assert_eq!(
            log.get("/a"),
            Some(Entry {
                rank: 3.0,
                last_used: NOW
            })
        );
        assert!(log.forget("/a"));
        assert!(!log.forget("/a"));
    }

    #[test]
    fn aging_bounds_total_rank_and_entries() {
        let mut log = PickLog::new();
        let n = MAX_ENTRIES + 50;
        for i in 0..n {
            log.record(&format!("/f{i}"), NOW - (n - i) as i64 * HOUR);
        }
        assert_eq!(log.len(), MAX_ENTRIES);
        // The oldest went, the newest stayed
        assert!(log.get("/f49").is_none());
        assert!(log.get("/f50").is_some());
        assert!(log.get(&format!("/f{}", n - 1)).is_some());

        let mut log = PickLog::new();
        log.record("/once", NOW);
        for _ in 0..MAX_TOTAL_RANK as usize {
            log.record("/often", NOW);
        }
        let total: f64 = log.iter().map(|(_, e)| e.rank).sum();
        assert!(total <= MAX_TOTAL_RANK, "{total}");
        assert!(log.get("/often").is_some());
        // Scaled below 1 and forgotten
        assert!(log.get("/once").is_none());
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("pick_log.txt");
        let mut log = PickLog::new();
        log.record("/home/u/a b\tc.txt", NOW);
        log.record("/x", NOW - DAY);
        log.record("/x", NOW - DAY);
        log.record(&source_key("bookmarks", "42"), NOW);
        log.save(&path).unwrap();
        assert_eq!(PickLog::load(&path), log);
        // No temporary file left behind
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# khala pick log"));
        assert!(text.contains("2\t1699913600\t/x\n"), "{text}");
    }

    #[test]
    fn missing_and_corrupt_files_are_lenient() {
        let dir = tempfile::tempdir().unwrap();
        assert!(PickLog::load(&dir.path().join("nope")).is_empty());
        let path = dir.path().join("pick_log.txt");
        std::fs::write(
            &path,
            b"garbage\n1\t2\n\xff\xfe\nx\t5\t/bad-rank\n3\tnan\t/bad-time\n\
              -1\t5\t/negative\ninf\t5\t/inf\n2.5\t100\t/good\n1\t7\t\n",
        )
        .unwrap();
        let log = PickLog::load(&path);
        assert_eq!(log.len(), 1);
        assert_eq!(
            log.get("/good"),
            Some(Entry {
                rank: 2.5,
                last_used: 100
            })
        );
        // A directory where the file should be: still empty, no panic
        assert!(PickLog::load(dir.path()).is_empty());
    }

    #[test]
    fn file_changes_merge_with_what_is_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pick_log.txt");
        let (_, saved) = record_in_file(&path, "/a", NOW);
        saved.unwrap();
        // Another process records in between
        let (_, saved) = record_in_file(&path, "/b", NOW);
        saved.unwrap();
        let (log, saved) = record_in_file(&path, "/a", NOW);
        saved.unwrap();
        assert_eq!(log.get("/a").unwrap().rank, 2.0);
        assert_eq!(log.get("/b").unwrap().rank, 1.0);
        let (log, saved) = forget_in_file(&path, "/a");
        saved.unwrap();
        assert!(log.get("/a").is_none());
        assert_eq!(PickLog::load(&path), log);
    }

    #[test]
    fn keys() {
        assert_eq!(file_key(Path::new("/a/b")), Some("/a/b".to_owned()));
        assert_eq!(file_key(Path::new("/a\nb")), None);
        assert_eq!(app_key("Firefox"), "app:Firefox");
        assert_eq!(command_key("Copy UUID"), "command:Copy UUID");
        assert_eq!(source_key("notes", "7"), "source:notes:7");
    }

    #[test]
    fn boosts_lookup() {
        assert!(PickLog::new().boosts(NOW).is_none());
        let mut log = PickLog::new();
        log.record("/home/u/config.ini", NOW);
        log.record("/x", NOW - 100 * WEEK);
        let boosts = log.boosts(NOW).unwrap();
        assert_eq!(boosts.len(), 2);
        assert_eq!(boosts.get(b"/home/u/config.ini"), Some(boost(4.0)));
        assert_eq!(boosts.get(b"/x"), Some(boost(0.25)));
        assert_eq!(boosts.get(b"/home/v/config.ini"), None);
        assert_eq!(boosts.get(b""), None);
        assert_eq!(boosts.apply(b"/nope", -0.0).to_bits(), (-0.0f32).to_bits());
        assert_eq!(boosts.apply(b"/x", 1.0), 1.0 + boost(0.25));
    }

    #[test]
    fn filter_rejects_most_unknown_keys() {
        let mut log = PickLog::new();
        for i in 0..MAX_ENTRIES {
            log.record(&format!("/home/user/projects/p{i}/src/main.rs"), NOW);
        }
        let boosts = log.boosts(NOW).unwrap();
        let passed = (0..100_000)
            .filter(|i| {
                let (a, b) = filter_bits(format!("/usr/share/doc/pkg{i}/README").as_bytes());
                boosts.filter[a / 64] & (1 << (a % 64)) != 0
                    && boosts.filter[b / 64] & (1 << (b % 64)) != 0
            })
            .count();
        assert!(passed < 2_000, "{passed} of 100000 passed the filter");
    }
}
