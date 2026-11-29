//! Indexer tests on temporary directory trees (port of `src/indexer_test.cpp`
//! plus cancellation, ignore rules, symlinks and permissions).

use khala_core::index::{IndexSnapshot, StreamingIndex};
use khala_core::indexer::{MAX_CHUNK_SIZE, ScanOptions, scan_streaming};
use khala_core::platform::path_bytes;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "khala_indexer_test_{name}_{}_{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Canonical, as the indexer reports canonical paths: like the
        // indexer, without the `\\?\` prefix Windows' canonicalize adds to
        // drive paths
        let canon = fs::canonicalize(&dir).unwrap();
        let canon = match canon.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
            _ => canon,
        };
        Self(canon)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Restore permissions possibly changed by tests
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_files(dir: &Path, count: usize, stem: &str) -> BTreeSet<PathBuf> {
    fs::create_dir_all(dir).unwrap();
    (0..count)
        .map(|i| {
            let f = dir.join(format!("{stem}_{i}.txt"));
            fs::write(&f, b"").unwrap();
            f
        })
        .collect()
}

struct Scanned {
    entries: Vec<Vec<u8>>,
    max_chunk: usize,
}

impl Scanned {
    fn set(&self) -> BTreeSet<Vec<u8>> {
        self.entries.iter().cloned().collect()
    }
    fn contains(&self, p: &Path) -> bool {
        self.entries.iter().any(|e| e == path_bytes(p))
    }
}

fn scan(options: &ScanOptions) -> Scanned {
    let index = StreamingIndex::new();
    scan_streaming(options, &index, &AtomicBool::new(false));
    assert!(index.is_scan_complete());
    let mut snap = IndexSnapshot::default();
    index.refresh(&mut snap);
    let mut entries = Vec::new();
    let mut max_chunk = 0;
    for chunk in &snap.chunks {
        max_chunk = max_chunk.max(chunk.len());
        entries.extend(chunk.iter().map(<[u8]>::to_vec));
    }
    assert_eq!(snap.total_files, entries.len());
    Scanned { entries, max_chunk }
}

fn opts(root: &Path) -> ScanOptions {
    ScanOptions {
        roots: vec![root.to_path_buf()],
        ..Default::default()
    }
}

fn assert_exact(scanned: &Scanned, expected: &BTreeSet<PathBuf>, ctx: &str) {
    assert!(
        scanned.max_chunk <= MAX_CHUNK_SIZE,
        "{ctx}: chunk of {} entries",
        scanned.max_chunk
    );
    let set = scanned.set();
    assert_eq!(set.len(), scanned.entries.len(), "{ctx}: duplicates");
    let want: BTreeSet<Vec<u8>> = expected.iter().map(|p| path_bytes(p).to_vec()).collect();
    let missing: Vec<_> = want.difference(&set).take(3).collect();
    let extra: Vec<_> = set.difference(&want).take(3).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "{ctx}: missing e.g. {missing:?}, unexpected e.g. {extra:?}"
    );
}

#[test]
fn flat_root_is_chunked() {
    let dir = TempDir::new("flat");
    let files = create_files(dir.path(), 3 * MAX_CHUNK_SIZE + 17, "flat");
    let s = scan(&opts(dir.path()));
    assert_exact(&s, &files, "flat root");
}

#[test]
fn expanded_subdirectories_are_chunked() {
    let dir = TempDir::new("shallow");
    let mut want = BTreeSet::new();
    for d in 0..3 {
        let sub = dir.path().join(format!("sub{d}"));
        want.extend(create_files(&sub, MAX_CHUNK_SIZE + 500, &format!("sub{d}")));
        want.insert(sub);
    }
    assert_exact(&scan(&opts(dir.path())), &want, "expanded subdirectories");
}

#[test]
fn all_directories_are_indexed_once() {
    let dir = TempDir::new("dirs");
    let par = std::thread::available_parallelism().map_or(1, |n| n.get());
    let top = 20;
    let fanout = (4 * par) / top + 10;
    let mut want = BTreeSet::new();
    for t in 0..top {
        let l1 = dir.path().join(format!("top{t}"));
        for f in 0..fanout {
            let l2 = l1.join(format!("mid{f}"));
            let l3 = l2.join("leaf");
            fs::create_dir_all(&l3).unwrap();
            fs::write(l3.join("file.txt"), b"").unwrap();
            want.insert(l3.join("file.txt"));
            want.insert(l3);
            want.insert(l2);
        }
        want.insert(l1);
    }
    assert_exact(&scan(&opts(dir.path())), &want, "nested directories");
}

#[test]
fn ignore_rules() {
    let dir = TempDir::new("ignore");
    let r = dir.path();
    fs::create_dir_all(r.join("keep/deep/.git/objects")).unwrap();
    fs::create_dir_all(r.join("skipme/inner")).unwrap();
    fs::create_dir_all(r.join("keep/skipme_not")).unwrap();
    fs::create_dir_all(r.join("a/b/node_modules/x")).unwrap();
    fs::write(r.join("keep/deep/file"), b"").unwrap();
    fs::write(r.join("keep/deep/.git/config"), b"").unwrap();
    fs::write(r.join("skipme/inner/f"), b"").unwrap();
    fs::write(r.join("a/b/node_modules/x/f"), b"").unwrap();
    fs::write(r.join("a/b/real"), b"").unwrap();
    // A *file* named like an ignored directory is still indexed
    fs::write(r.join("keep/.git_file"), b"").unwrap();
    fs::write(r.join("keep/node_modules"), b"").unwrap();

    let mut o = opts(r);
    o.ignore_dirs.insert(r.join("skipme"));
    o.ignore_dir_names.insert(".git".into());
    o.ignore_dir_names.insert("node_modules".into());
    let s = scan(&o);
    let want: BTreeSet<PathBuf> = [
        "keep",
        "keep/deep",
        "keep/deep/file",
        "keep/skipme_not",
        "keep/.git_file",
        "keep/node_modules",
        "a",
        "a/b",
        "a/b/real",
    ]
    .iter()
    // Components, not `join("a/b")`: that keeps the `/` on Windows
    .map(|p| p.split('/').fold(r.to_path_buf(), |path, c| path.join(c)))
    .collect();
    assert_exact(&s, &want, "ignore rules");
}

#[test]
fn ignored_dir_inside_expanded_levels() {
    // Ignored directories must also be honoured while roots are expanded
    // breadth-first (shallow tree: everything is expanded).
    let dir = TempDir::new("ignore_top");
    fs::create_dir_all(dir.path().join("ign/sub")).unwrap();
    fs::create_dir_all(dir.path().join("ok")).unwrap();
    let mut o = opts(dir.path());
    o.ignore_dir_names.insert("ign".into());
    let s = scan(&o);
    assert!(s.contains(&dir.path().join("ok")));
    assert!(!s.contains(&dir.path().join("ign")));
    assert!(!s.contains(&dir.path().join("ign/sub")));
}

#[test]
fn missing_root_completes_scan() {
    let index = StreamingIndex::new();
    let o = ScanOptions {
        roots: vec![PathBuf::from("/definitely/not/here/khala")],
        ..Default::default()
    };
    scan_streaming(&o, &index, &AtomicBool::new(false));
    assert!(index.is_scan_complete());
    assert_eq!(index.total_files(), 0);
}

#[test]
fn multiple_roots() {
    let a = TempDir::new("ra");
    let b = TempDir::new("rb");
    let mut want = create_files(a.path(), 5, "a");
    want.extend(create_files(b.path(), 5, "b"));
    let o = ScanOptions {
        roots: vec![a.path().to_path_buf(), b.path().to_path_buf()],
        ..Default::default()
    };
    assert_exact(&scan(&o), &want, "two roots");
}

/// Deviation from the C++, which follows directory symlinks in its
/// breadth-first phase: like `/bin -> usr/bin` with root `/`, a top-level
/// directory link is indexed itself but its contents only once, under the
/// real path.
#[cfg(unix)]
#[test]
fn top_level_directory_symlink_is_not_duplicated() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new("toplink");
    let r = dir.path();
    create_files(&r.join("usr/bin"), 3, "tool");
    symlink(r.join("usr/bin"), r.join("bin")).unwrap();

    let mut want: BTreeSet<PathBuf> = create_files(&r.join("usr/bin"), 3, "tool");
    want.extend([r.join("usr"), r.join("usr/bin"), r.join("bin")]);
    let s = scan(&opts(r));
    assert_exact(&s, &want, "top-level dir symlink");
    assert!(!s.contains(&r.join("bin/tool_0.txt")));
}

#[cfg(unix)]
#[test]
fn symlinks_do_not_loop() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new("loop");
    let r = dir.path();
    fs::create_dir_all(r.join("a/b")).unwrap();
    fs::write(r.join("a/b/file"), b"").unwrap();
    symlink(r, r.join("a/b/loop_to_root")).unwrap();
    symlink(r.join("a"), r.join("a/b/loop_to_a")).unwrap();
    symlink(r.join("a/b/file"), r.join("filelink")).unwrap();
    symlink(r.join("nonexistent"), r.join("broken")).unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let o = opts(r);
    std::thread::spawn(move || {
        let _ = tx.send(scan(&o));
    });
    let s = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("scan hangs on a symlink loop");
    let want: BTreeSet<PathBuf> = [
        "a",
        "a/b",
        "a/b/file",
        "a/b/loop_to_root",
        "a/b/loop_to_a",
        "filelink",
    ]
    .iter()
    .map(|p| r.join(p))
    .collect();
    assert_exact(&s, &want, "symlinks");
}

#[cfg(unix)]
#[test]
fn unreadable_directory_is_skipped() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("perm");
    let r = dir.path();
    fs::create_dir_all(r.join("open")).unwrap();
    fs::create_dir_all(r.join("locked/inner")).unwrap();
    fs::write(r.join("open/f"), b"").unwrap();
    fs::write(r.join("locked/inner/g"), b"").unwrap();
    fs::set_permissions(r.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(r.join("locked")).is_ok() {
        // Running as root: permissions don't apply
        fs::set_permissions(r.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let s = scan(&opts(r));
    fs::set_permissions(r.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    let want: BTreeSet<PathBuf> = ["open", "open/f", "locked"]
        .iter()
        .map(|p| r.join(p))
        .collect();
    assert_exact(&s, &want, "unreadable dir");
}

#[cfg(unix)]
#[test]
fn non_utf8_names() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let dir = TempDir::new("bytes");
    let name = OsString::from_vec(vec![b'f', 0xff, 0xfe, b'.', b't']);
    let f = dir.path().join(name);
    fs::write(&f, b"").unwrap();
    let s = scan(&opts(dir.path()));
    assert_exact(&s, &BTreeSet::from([f]), "non-utf8");
}

#[test]
fn stop_flag_stops_promptly_and_completes() {
    let dir = TempDir::new("stop");
    // ~20k directories with a file each
    for t in 0..40 {
        for m in 0..50 {
            let d = dir.path().join(format!("t{t}/m{m}/leaf"));
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("f"), b"").unwrap();
        }
    }
    let total = scan(&opts(dir.path())).entries.len();

    // Already set: returns at once with (almost) nothing
    let index = StreamingIndex::new();
    let stop = AtomicBool::new(true);
    let t0 = Instant::now();
    scan_streaming(&opts(dir.path()), &index, &stop);
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert!(index.is_scan_complete());
    assert!(index.total_files() < total / 2);

    // Set while scanning
    let index = StreamingIndex::new();
    let stop = AtomicBool::new(false);
    let o = opts(dir.path());
    std::thread::scope(|s| {
        s.spawn(|| {
            while index.total_files() == 0 {
                std::thread::yield_now();
            }
            stop.store(true, Ordering::Relaxed);
        });
        let t0 = Instant::now();
        scan_streaming(&o, &index, &stop);
        assert!(t0.elapsed() < Duration::from_secs(5));
    });
    assert!(index.is_scan_complete());
}

#[test]
fn dirs_only_skips_files_at_every_depth() {
    let dir = TempDir::new("dirs_only");
    let mut want = BTreeSet::new();
    // Deep enough that both the breadth-first expansion and the workers'
    // depth-first scan emit some of them
    for d in 0..40 {
        let sub = dir.path().join(format!("d{d}"));
        let deep = sub.join("x").join("y");
        create_files(&deep, 3, "f");
        create_files(&sub, 2, "top");
        want.extend([sub.clone(), sub.join("x"), deep]);
    }
    create_files(dir.path(), 5, "root");
    let options = ScanOptions {
        dirs_only: true,
        ..opts(dir.path())
    };
    assert_exact(&scan(&options), &want, "dirs only");
}

#[test]
fn entries_are_flagged_as_directories_or_not() {
    let dir = TempDir::new("dir_flags");
    for d in 0..40 {
        create_files(&dir.path().join(format!("d{d}/x")), 3, "f");
    }
    create_files(dir.path(), 5, "root");
    let index = StreamingIndex::new();
    scan_streaming(&opts(dir.path()), &index, &AtomicBool::new(false));
    let mut snap = IndexSnapshot::default();
    index.refresh(&mut snap);
    let mut dirs = 0;
    for chunk in &snap.chunks {
        for (i, path) in chunk.iter().enumerate() {
            let path = std::path::PathBuf::from(String::from_utf8_lossy(path).into_owned());
            assert_eq!(chunk.is_dir(i), path.is_dir(), "{}", path.display());
            dirs += usize::from(chunk.is_dir(i));
        }
    }
    assert_eq!(dirs, 80);
}
