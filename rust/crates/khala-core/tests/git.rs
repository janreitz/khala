//! The git lens against a real repository made in a temp directory. Skipped
//! when git isn't installed. Setup commands ignore the user's and system's
//! git config, and name the author with `-c`, so nothing depends on them.

use khala_core::git::{self, Change};
use std::path::Path;
use std::process::Command;

fn have_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

/// Runs git in `dir` with an isolated config, panicking on failure
fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Khala Test",
            "-c",
            "user.email=test@example.com",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn lists_changes_commits_and_branches() {
    if !have_git() {
        eprintln!("git not installed, skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git_in(repo, &["init", "-q"]);
    std::fs::write(repo.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(repo.join("old name.txt"), "moved\n").unwrap();
    git_in(repo, &["add", "."]);
    git_in(repo, &["commit", "-q", "-m", "First commit"]);
    git_in(repo, &["branch", "feature"]);

    // Unstaged edit, staged rename, untracked file in a subdirectory
    std::fs::write(repo.join("a.txt"), "one\n2\nthree\nfour\n").unwrap();
    git_in(repo, &["mv", "old name.txt", "new name.txt"]);
    std::fs::create_dir(repo.join("sub")).unwrap();
    std::fs::write(repo.join("sub/new file.rs"), "fn main() {}\n\n").unwrap();

    let snap = git::snapshot(Path::new("git"), &repo.join("sub")).unwrap();
    assert_eq!(
        snap.root.canonicalize().unwrap(),
        repo.canonicalize().unwrap()
    );
    assert_eq!(snap.head.branch.as_deref(), Some("main"));
    let find = |rel: &str| -> &Change {
        snap.changes
            .iter()
            .find(|c| c.rel == Path::new(rel))
            .unwrap_or_else(|| panic!("{rel} in {:?}", snap.changes))
    };
    let a = find("a.txt");
    assert_eq!(
        (a.label().as_str(), a.added, a.removed),
        ("M", Some(2), Some(1))
    );
    let renamed = find("new name.txt");
    assert_eq!(renamed.label(), "R");
    assert_eq!(renamed.orig.as_deref(), Some(Path::new("old name.txt")));
    let untracked = find("sub/new file.rs");
    assert_eq!(
        (untracked.label().as_str(), untracked.added),
        ("??", Some(2))
    );

    assert_eq!(snap.commits.len(), 1);
    assert_eq!(snap.commits[0].subject, "First commit");
    assert_eq!(snap.commits[0].author, "Khala Test");
    let names: Vec<_> = snap.branches.iter().map(|b| b.name.as_str()).collect();
    assert!(
        names.contains(&"main") && names.contains(&"feature"),
        "{names:?}"
    );
    assert!(snap.branches.iter().any(|b| b.name == "main" && b.current));

    // The details the preview shows
    let (diff, cut) = git::diff(Path::new("git"), &snap.root, a, false).unwrap();
    assert!(
        !cut && diff.contains("@@") && diff.contains("+four"),
        "{diff}"
    );
    let (staged, _) = git::diff(Path::new("git"), &snap.root, renamed, true).unwrap();
    assert!(staged.contains("rename from old name.txt"), "{staged}");
    let (show, _) = git::show(Path::new("git"), &snap.root, &snap.commits[0].hash).unwrap();
    assert!(
        show.contains("First commit") && show.contains("+one"),
        "{show}"
    );
    let log = git::branch_log(Path::new("git"), &snap.root, "feature", 10).unwrap();
    assert_eq!(log.len(), 1);
}
