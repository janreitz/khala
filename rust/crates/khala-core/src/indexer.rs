//! Parallel, streaming filesystem scan.
//!
//! Ports `scan_filesystem_streaming` and `scan_subtree_streaming` from
//! `src/indexer.cpp`: expand the roots breadth-first until there are at least
//! `4 × available_parallelism` directories, emit those top entries, then scan
//! the subtrees on worker threads, each emitting chunks of at most
//! [`MAX_CHUNK_SIZE`] paths into the index as it goes. Directories are
//! indexed too, not only files. Permission errors and unreadable entries are
//! skipped and logged, not fatal.
//!
//! Deviation: the scan is cancellable via `stop`. The C++ can't be stopped,
//! which is why quitting khala waits for the full scan of `/` to finish.

use crate::index::StreamingIndex;
use crate::packed::PackedStrings;
use crate::platform::path_bytes;
use std::collections::{BTreeSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

/// Typical path length, to size chunk buffers
const AVG_PATH_LEN: usize = 64;

/// Maximum number of paths per index chunk. The ranker stores local indices
/// within a chunk as `u16`, so this must stay below 65536.
pub const MAX_CHUNK_SIZE: usize = 1024;

#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub roots: Vec<PathBuf>,
    /// Full paths whose subtrees are skipped (the directory itself too)
    pub ignore_dirs: BTreeSet<PathBuf>,
    /// Directory names skipped wherever they occur, e.g. `.git`
    pub ignore_dir_names: BTreeSet<OsString>,
    /// Index only directories (and links to them), not files: for a
    /// directory jumper, where files would only be noise
    pub dirs_only: bool,
}

/// What a directory entry is, as far as the index cares
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    /// A real directory: indexed and descended into
    Dir,
    /// A symlink to a directory: indexed, never descended into (no loops)
    DirLink,
    /// Sockets, devices, broken symlinks, ...
    Other,
}

fn classify(entry: &fs::DirEntry) -> Kind {
    let Ok(ft) = entry.file_type() else {
        return Kind::Other;
    };
    if ft.is_dir() {
        Kind::Dir
    } else if ft.is_file() {
        Kind::File
    } else if ft.is_symlink() {
        // The only case needing an extra stat; follows the link
        match fs::metadata(entry.path()) {
            Ok(m) if m.is_dir() => Kind::DirLink,
            Ok(m) if m.is_file() => Kind::File,
            _ => Kind::Other,
        }
    } else {
        Kind::Other
    }
}

/// Collects paths into chunks of at most [`MAX_CHUNK_SIZE`] and hands full
/// ones to the index.
struct Emitter<'a> {
    index: &'a StreamingIndex,
    chunk: PackedStrings,
}

impl<'a> Emitter<'a> {
    fn new(index: &'a StreamingIndex) -> Self {
        Self {
            index,
            chunk: PackedStrings::with_capacity(MAX_CHUNK_SIZE, AVG_PATH_LEN),
        }
    }

    fn push(&mut self, path: &Path, is_dir: bool) {
        self.chunk.push_entry(path_bytes(path), is_dir);
        if self.chunk.len() >= MAX_CHUNK_SIZE {
            let full = std::mem::replace(
                &mut self.chunk,
                PackedStrings::with_capacity(MAX_CHUNK_SIZE, AVG_PATH_LEN),
            );
            self.index.add_chunk(full);
        }
    }

    fn finish(mut self) {
        self.chunk.shrink_to_fit();
        self.index.add_chunk(self.chunk);
    }
}

struct Scan<'a> {
    ignore_dirs: &'a BTreeSet<PathBuf>,
    ignore_dir_names: &'a BTreeSet<OsString>,
    dirs_only: bool,
    index: &'a StreamingIndex,
    stop: &'a AtomicBool,
}

impl Scan<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Reads one directory, emitting its entries. `path` is the directory's
    /// path and is used as a scratch buffer for the entries' paths. Returns
    /// the real subdirectories (by name), or `None` if it can't be read.
    /// Ignored directories are neither emitted nor returned.
    fn read_dir(
        &self,
        path: &mut PathBuf,
        emit: &mut Emitter,
        subdirs: &mut Vec<OsString>,
    ) -> bool {
        let Ok(rd) = fs::read_dir(&*path) else {
            return false;
        };
        for entry in rd {
            let Ok(entry) = entry else { continue };
            let kind = classify(&entry);
            if kind == Kind::Other {
                continue;
            }
            let name = entry.file_name();
            let is_dir = kind != Kind::File;
            if is_dir && self.ignore_dir_names.contains(&name) {
                continue;
            }
            path.push(&name);
            let ignored = is_dir && self.ignore_dirs.contains(path.as_path());
            if !ignored && (is_dir || !self.dirs_only) {
                emit.push(path, is_dir);
            }
            path.pop();
            if kind == Kind::Dir && !ignored {
                subdirs.push(name);
            }
        }
        true
    }

    /// Depth-first scan of everything below `path` (which itself is not
    /// emitted). Port of `scan_subtree_streaming`.
    fn scan_subtree(&self, path: &mut PathBuf, emit: &mut Emitter) {
        if self.stopped() {
            return;
        }
        let mut subdirs = Vec::new();
        self.read_dir(path, emit, &mut subdirs);
        for name in subdirs {
            path.push(name);
            self.scan_subtree(path, emit);
            path.pop();
        }
    }
}

/// Marks the scan complete when dropped, on every exit path (also panics).
struct CompleteOnDrop<'a>(&'a StreamingIndex);

impl Drop for CompleteOnDrop<'_> {
    fn drop(&mut self) {
        self.0.mark_scan_complete();
    }
}

/// `fs::canonicalize`, without the `\\?\` prefix Windows adds. The scan
/// reports paths below the roots canonicalized like this.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    let canon = fs::canonicalize(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = canon.as_os_str().encode_wide().collect();
        let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
        // Only plain drive paths (`\\?\C:\...`); UNC and others stay verbatim.
        if wide.starts_with(&prefix) && wide.get(prefix.len() + 1) == Some(&(b':' as u16)) {
            return Ok(PathBuf::from(OsString::from_wide(&wide[prefix.len()..])));
        }
    }
    Ok(canon)
}

/// Scans `options.roots` into `index` and marks the scan complete when done,
/// also when stopped early or when no root is readable. Returns once all
/// worker threads have finished. Checks `stop` regularly (at least once per
/// directory) and returns promptly once it's set.
pub fn scan_streaming(options: &ScanOptions, index: &StreamingIndex, stop: &AtomicBool) {
    let _complete = CompleteOnDrop(index);
    let scan = Scan {
        ignore_dirs: &options.ignore_dirs,
        ignore_dir_names: &options.ignore_dir_names,
        dirs_only: options.dirs_only,
        index,
        stop,
    };
    let parallelism = thread::available_parallelism().map_or(1, |n| n.get());
    let min_work_units = parallelism * 4;

    let mut to_expand: VecDeque<PathBuf> = VecDeque::new();
    for root in &options.roots {
        match canonical(root) {
            Ok(p) => to_expand.push_back(p),
            Err(e) => eprintln!("khala: error reading index root {}: {e}", root.display()),
        }
    }
    if to_expand.is_empty() {
        eprintln!("khala: no valid index roots available");
        return;
    }

    // Breadth-first expansion: emit entries of the shallowest directories
    // until there are enough directories to keep all workers busy.
    let mut top = Emitter::new(index);
    let mut subdirs = Vec::new();
    while !to_expand.is_empty() && to_expand.len() < min_work_units && !scan.stopped() {
        let mut path = to_expand.pop_front().expect("checked non-empty");
        subdirs.clear();
        scan.read_dir(&mut path, &mut top, &mut subdirs);
        to_expand.extend(subdirs.drain(..).map(|name| path.join(name)));
    }
    top.finish();
    if scan.stopped() {
        return;
    }

    let work_units: Vec<PathBuf> = to_expand.into();
    let next = AtomicUsize::new(0);
    let num_threads = work_units.len().min(parallelism);
    thread::scope(|s| {
        for _ in 0..num_threads {
            s.spawn(|| {
                let mut emit = Emitter::new(index);
                while let Some(unit) = work_units.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if scan.stopped() {
                        break;
                    }
                    scan.scan_subtree(&mut unit.clone(), &mut emit);
                }
                emit.finish();
            });
        }
    });
}
