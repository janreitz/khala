//! The git lens (`@` prefix, experimental): a repository's changes, recent
//! commits and branches as list items, see `khala_core::git`.
//!
//! The rows come in sections, each led by a header row that can't be
//! selected ([`skip_headers`] moves past it). Text after `@` filters every
//! section with the fuzzy scorer, best match first within its section.
//! Kept in this module (and `AppMode::GitLens`) so it's easy to drop.

use crate::state::{AppMode, State};
use khala_core::actions::{Command, Item};
use khala_core::fuzzy;
use khala_core::git::{Branch, Change, Commit, GitSnapshot, GitUpdate};
use khala_core::platform::{display_path, path_bytes};
use khala_core::ranker::rank_top_n;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Changes,
    Commits,
    Branches,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::Changes => "CHANGES",
            Section::Commits => "RECENT COMMITS",
            Section::Branches => "BRANCHES",
        }
    }
}

/// What one git lens item stands for, kept next to the items
/// (`State::git_rows`) so frontends can draw them their own way
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitRow {
    /// A section's title and how many rows it has (after filtering)
    Header(Section, usize),
    /// `root` is the repository's top level
    Change {
        root: PathBuf,
        change: Change,
    },
    Commit {
        root: PathBuf,
        commit: Commit,
    },
    Branch {
        root: PathBuf,
        branch: Branch,
    },
}

impl GitRow {
    pub fn is_header(&self) -> bool {
        matches!(self, GitRow::Header(..))
    }
}

/// The text a row is filtered by and its title starts with
pub fn row_text(row: &GitRow) -> String {
    match row {
        GitRow::Header(section, _) => section.title().to_owned(),
        GitRow::Change { change, .. } => display_path(path_bytes(&change.rel)),
        GitRow::Commit { commit, .. } => format!("{} {}", commit.short, commit.subject),
        GitRow::Branch { branch, .. } => branch.name.clone(),
    }
}

/// The items and rows for a refresh's result, filtered by `query`. A failed
/// refresh is one item saying why, and no rows.
pub fn convert_git_update(update: &GitUpdate, query: &str) -> (Vec<Item>, Vec<GitRow>) {
    match &update.result {
        Ok(snapshot) => {
            let rows = rows(snapshot, query);
            (rows.iter().map(item).collect(), rows)
        }
        Err(error) => {
            let item = Item {
                title: format!("\u{26a0} {error}"),
                description: String::new(),
                path: None,
                command: Command::Noop,
                hotkey: None,
            };
            (vec![item], vec![])
        }
    }
}

fn rows(snapshot: &GitSnapshot, query: &str) -> Vec<GitRow> {
    let root = &snapshot.root;
    let changes = snapshot.changes.iter().map(|change| GitRow::Change {
        root: root.clone(),
        change: change.clone(),
    });
    let commits = snapshot.commits.iter().map(|commit| GitRow::Commit {
        root: root.clone(),
        commit: commit.clone(),
    });
    let branches = snapshot.branches.iter().map(|branch| GitRow::Branch {
        root: root.clone(),
        branch: branch.clone(),
    });
    let query = fuzzy::lowercase_query(query);
    let mut out = Vec::new();
    for (section, section_rows) in [
        (Section::Changes, changes.collect::<Vec<_>>()),
        (Section::Commits, commits.collect()),
        (Section::Branches, branches.collect()),
    ] {
        let ranked = if query.is_empty() {
            section_rows
        } else {
            let texts: Vec<String> = section_rows.iter().map(row_text).collect();
            rank_top_n(
                &texts,
                |text| fuzzy::score(text.as_bytes(), &query),
                texts.len(),
            )
            .into_iter()
            .map(|(i, _)| section_rows[i].clone())
            .collect()
        };
        if !ranked.is_empty() {
            out.push(GitRow::Header(section, ranked.len()));
            out.extend(ranked);
        }
    }
    out
}

/// The item for a row: a change is a file result (it opens, and in the
/// shell integration inserts its path); a commit copies its hash, a branch
/// its name
fn item(row: &GitRow) -> Item {
    let text = row_text(row);
    let (title, description, path, command) = match row {
        GitRow::Header(_, n) => (format!("{text} ({n})"), String::new(), None, Command::Noop),
        GitRow::Change { root, change } => {
            let path = root.join(&change.rel);
            (
                format!("{} {text}", change.label()),
                counts(change),
                Some(path.clone()),
                Command::OpenFile(path),
            )
        }
        GitRow::Commit { commit, .. } => (
            text,
            commit.author.clone(),
            None,
            Command::CopyText(commit.short.clone()),
        ),
        GitRow::Branch { branch, .. } => (
            format!("{}{text}", if branch.current { "* " } else { "" }),
            branch.subject.clone(),
            None,
            Command::CopyText(branch.name.clone()),
        ),
    };
    Item {
        title,
        description,
        path,
        command,
        hotkey: None,
    }
}

/// `+12 −3`, the parts there are
pub fn counts(change: &Change) -> String {
    let added = change.added.filter(|&n| n > 0).map(|n| format!("+{n}"));
    let removed = change
        .removed
        .filter(|&n| n > 0)
        .map(|n| format!("\u{2212}{n}"));
    [added, removed]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Moves the selection off a header row: on in the direction it moved from
/// `before`, back if there's nothing that way
pub fn skip_headers(state: &mut State, before: usize) {
    if !matches!(state.mode, AppMode::GitLens { .. }) {
        return;
    }
    let is_header = |i: usize| state.git_rows.get(i).is_some_and(GitRow::is_header);
    let i = state.selected;
    if !is_header(i) {
        return;
    }
    let selectable = |i: &usize| !is_header(*i);
    let forward = (i + 1..state.git_rows.len()).find(selectable);
    let backward = (0..i).rev().find(selectable);
    let next = if i >= before {
        forward.or(backward)
    } else {
        backward.or(forward)
    };
    if let Some(next) = next {
        state.selected = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khala_core::git::HeadInfo;

    fn snapshot() -> GitSnapshot {
        let change = |rel: &str, index, worktree, added| Change {
            rel: rel.into(),
            orig: None,
            index,
            worktree,
            added,
            removed: (added.is_some() && index != '?').then_some(1),
        };
        GitSnapshot {
            root: "/repo".into(),
            head: HeadInfo {
                branch: Some("main".into()),
                ahead_behind: None,
            },
            changes: vec![
                change("src/view.rs", '.', 'M', Some(12)),
                change("src/grep.rs", '?', '?', Some(268)),
            ],
            changes_capped: false,
            commits: vec![Commit {
                hash: "f50645f00".into(),
                short: "f50645f".into(),
                author: "Ann".into(),
                time: 0,
                subject: "Prefer X11 in egui".into(),
            }],
            branches: vec![Branch {
                name: "main".into(),
                current: true,
                short: "f50645f".into(),
                time: 0,
                subject: "Prefer X11 in egui".into(),
            }],
        }
    }

    fn update() -> GitUpdate {
        GitUpdate {
            generation: 1,
            result: Ok(snapshot()),
        }
    }

    #[test]
    fn sections_with_headers() {
        let (items, rows) = convert_git_update(&update(), "");
        let titles: Vec<_> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "CHANGES (2)",
                "M src/view.rs",
                "?? src/grep.rs",
                "RECENT COMMITS (1)",
                "f50645f Prefer X11 in egui",
                "BRANCHES (1)",
                "* main",
            ]
        );
        assert_eq!(items[1].description, "+12 \u{2212}1");
        assert_eq!(items[2].description, "+268");
        assert_eq!(
            items[1].command,
            Command::OpenFile("/repo/src/view.rs".into())
        );
        assert_eq!(items[1].path, Some("/repo/src/view.rs".into()));
        assert_eq!(items[4].command, Command::CopyText("f50645f".into()));
        assert_eq!(items[6].command, Command::CopyText("main".into()));
        assert!(rows[0].is_header() && !rows[1].is_header());
    }

    #[test]
    fn query_filters_and_drops_empty_sections() {
        let (items, _) = convert_git_update(&update(), "grep");
        let titles: Vec<_> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["CHANGES (1)", "?? src/grep.rs"]);
        let (items, _) = convert_git_update(&update(), "x11");
        assert_eq!(items[0].title, "RECENT COMMITS (1)");

        let failed = GitUpdate {
            generation: 2,
            result: Err("not a git repository".into()),
        };
        let (items, rows) = convert_git_update(&failed, "");
        assert!(items[0].title.contains("not a git repository") && rows.is_empty());
    }

    #[test]
    fn headers_are_skipped() {
        let mut state = State::new(vec![], false);
        state.mode = AppMode::GitLens {
            query: String::new(),
        };
        (state.items, state.git_rows) = convert_git_update(&update(), "");
        state.selected = 0;
        skip_headers(&mut state, 0);
        assert_eq!(state.selected, 1);
        // Down from the last change onto the commits' header
        state.selected = 3;
        skip_headers(&mut state, 2);
        assert_eq!(state.selected, 4);
        // Up from the first commit onto it
        state.selected = 3;
        skip_headers(&mut state, 4);
        assert_eq!(state.selected, 2);
        // Up onto the first header: back down
        state.selected = 0;
        skip_headers(&mut state, 1);
        assert_eq!(state.selected, 1);
    }
}
