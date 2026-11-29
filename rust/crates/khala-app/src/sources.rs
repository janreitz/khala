//! Custom sources in the app: routing `;` queries to sources, ranking their
//! items, mixing them into file search and their action menu. The sources
//! themselves (running `list_cmd`, parsing) are `khala_core::sources`.
//!
//! Ranking uses the same fuzzy scorer as everything else, over the title and
//! the description. In file search, sources with `mix=true` add their best
//! [`MIX_MAX`] matches for a non-empty query, merged with the file results
//! by score (ties go to the file): the same scorer makes the scores
//! comparable enough, and a short title that matches well deserves to be
//! near the top.

use crate::state::{AppMode, State};
use khala_core::actions::{Command, Item};
use khala_core::fuzzy;
use khala_core::platform::{display_path, path_bytes};
use khala_core::ranker::rank_top_n;
use khala_core::sources::{
    SIGIL, SourceCommand, SourceDef, SourceItem, Sources, default_url_action, key,
};
use std::path::Path;
use std::sync::Arc;

/// Source items mixed into file search, at most
pub const MIX_MAX: usize = 10;
/// Items listed in source search, at most
pub const MAX_ITEMS: usize = 1000;

/// What a source item row stands for (kept next to the items, like
/// `State::grep_rows`)
#[derive(Debug, Clone, PartialEq)]
pub struct SourceRow {
    pub def: Arc<SourceDef>,
    pub item: SourceItem,
    /// `source:<name>:<id or title>`, see [`khala_core::sources::key`]
    pub key: String,
}

/// For the status line in source search
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceSummary {
    /// Sources searched
    pub sources: usize,
    /// Any of them still running
    pub running: bool,
    /// Bad lines, summed
    pub skipped: usize,
}

/// Where a `;` query goes
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route<'a> {
    /// Indices into the source list
    pub sources: Vec<usize>,
    pub query: &'a str,
    /// The source named by its prefix, if one was
    pub source: Option<String>,
}

/// `;query` searches all sources, `;<prefix> query` the one with that
/// prefix. `None` if `input` isn't a source query.
pub fn route<'a>(input: &'a str, defs: &[Arc<SourceDef>]) -> Option<Route<'a>> {
    let rest = input.strip_prefix(SIGIL)?;
    if let Some((word, query)) = rest.split_once(' ')
        && let Some(index) = defs.iter().position(|d| d.prefix.as_deref() == Some(word))
    {
        return Some(Route {
            sources: vec![index],
            query,
            source: Some(defs[index].title.clone()),
        });
    }
    Some(Route {
        sources: (0..defs.len()).collect(),
        query: rest,
        source: None,
    })
}

/// The list item for a source item: file-like with a path, else running
/// the source's action (a URL without one opens, anything else copies its
/// title)
pub fn to_item(def: &SourceDef, item: &SourceItem) -> Item {
    if let Some(path) = &item.path {
        let command = if item.is_dir {
            Command::OpenDirectory(path.clone())
        } else {
            Command::OpenFile(path.clone())
        };
        let description = if item.description.is_empty() {
            display_path(path_bytes(path))
        } else {
            item.description.clone()
        };
        return Item {
            title: item.title.clone(),
            description,
            path: Some(path.clone()),
            command,
            hotkey: None,
        };
    }
    let command = match (&def.action, &item.url) {
        (Some(action), _) => Command::Source(SourceCommand::new(def, item, action)),
        (None, Some(_)) => Command::Source(SourceCommand::new(def, item, default_url_action())),
        (None, None) => Command::CopyText(item.title.clone()),
    };
    Item {
        title: item.title.clone(),
        description: item.description.clone(),
        path: None,
        command,
        hotkey: None,
    }
}

fn row(def: &Arc<SourceDef>, item: &SourceItem) -> SourceRow {
    SourceRow {
        def: Arc::clone(def),
        item: item.clone(),
        key: key(&def.name, item),
    }
}

/// Adds the frecency boost for an item's key to its score
pub type Boost<'a> = &'a dyn Fn(&str, f32) -> f32;

/// The best (up to `limit`) items of `which` sources for `query`, best
/// first, with their scores. An empty query keeps the sources' own order,
/// except that picked items (`boost` raises their score) come first.
pub fn rank(
    sources: &Sources,
    which: &[usize],
    query: &str,
    limit: usize,
    boost: Boost,
) -> Vec<(f32, Item, SourceRow)> {
    let defs = sources.defs();
    let mut all: Vec<(&Arc<SourceDef>, SourceItem)> = Vec::new();
    for &i in which {
        let status = sources.status(i);
        all.extend(status.items.iter().map(|item| (&defs[i], item.clone())));
    }
    let ranked: Vec<(usize, f32)> = if query.is_empty() {
        let mut boosted: Vec<(usize, f32)> = all
            .iter()
            .enumerate()
            .map(|(i, (def, item))| (i, boost(&key(&def.name, item), 0.0)))
            .collect();
        // Stable: unpicked items keep the sources' order
        boosted.sort_by(|a, b| b.1.total_cmp(&a.1));
        boosted.truncate(limit);
        boosted
    } else {
        let query = fuzzy::lowercase_query(query);
        rank_top_n(
            &all,
            |(def, item)| {
                let score = fuzzy::score(
                    format!("{} {}", item.title, item.description).as_bytes(),
                    &query,
                )?;
                Some(boost(&key(&def.name, item), score))
            },
            limit,
        )
    };
    ranked
        .into_iter()
        .map(|(i, score)| {
            let (def, item) = &all[i];
            (score, to_item(def, item), row(def, item))
        })
        .collect()
}

/// Shows the items of a source search: failed sources first, as errors,
/// then the ranked items. Without any sources, a row saying where to put
/// them (`sources_dir`).
pub fn show_search(
    state: &mut State,
    sources: &Sources,
    route: &Route,
    boost: Boost,
    sources_dir: &Path,
) {
    let mut items = Vec::new();
    let mut rows = Vec::new();
    if sources.defs().is_empty() {
        items.push(Item {
            title: format!(
                "No custom sources yet: add .ini files to {}",
                sources_dir.display()
            ),
            description:
                "The README's \"Custom Sources\" section and the samples in sources/ show how"
                    .into(),
            path: None,
            command: Command::Noop,
            hotkey: None,
        });
        rows.push(None);
    }
    let mut summary = SourceSummary {
        sources: route.sources.len(),
        ..SourceSummary::default()
    };
    for &i in &route.sources {
        let status = sources.status(i);
        summary.running |= status.running || !status.loaded;
        summary.skipped += status.skipped;
        if let Some(error) = status.error {
            items.push(Item {
                title: format!("\u{26a0} {error}"),
                description: String::new(),
                path: None,
                command: Command::Noop,
                hotkey: None,
            });
            rows.push(None);
        }
    }
    for (_, item, row) in rank(sources, &route.sources, route.query, MAX_ITEMS, boost) {
        items.push(item);
        rows.push(Some(row));
    }
    state.items = items;
    state.source_rows = rows;
    state.source_summary = Some(summary);
    if state.selected >= state.items.len() {
        state.selected = 0;
    }
}

/// File results with the mixed-in source items, merged by score
pub fn mix(
    files: Vec<Item>,
    file_scores: &[f32],
    sources: &Sources,
    query: &str,
    boost: Boost,
) -> (Vec<Item>, Vec<Option<SourceRow>>) {
    let which: Vec<usize> = sources
        .defs()
        .iter()
        .enumerate()
        .filter(|(_, d)| d.mix)
        .map(|(i, _)| i)
        .collect();
    if query.is_empty() || which.is_empty() {
        let rows = vec![None; files.len()];
        return (files, rows);
    }
    let mut mixed = rank(sources, &which, query, MIX_MAX, boost)
        .into_iter()
        .peekable();
    let mut items = Vec::with_capacity(files.len() + MIX_MAX);
    let mut rows = Vec::with_capacity(files.len() + MIX_MAX);
    for (file, &score) in files.into_iter().zip(file_scores) {
        while let Some((s, ..)) = mixed.peek()
            && *s > score
        {
            let (_, item, row) = mixed.next().expect("peeked");
            items.push(item);
            rows.push(Some(row));
        }
        items.push(file);
        rows.push(None);
    }
    for (_, item, row) in mixed {
        items.push(item);
        rows.push(Some(row));
    }
    (items, rows)
}

/// The actions of the selected source item that has no path: its action,
/// then copying what it has. `false` if the selection isn't one.
pub fn try_open_menu(state: &mut State) -> bool {
    let Some(row) = state.source_row(state.selected).cloned() else {
        return false;
    };
    let Some(item) = state.selected_item().cloned() else {
        return false;
    };
    let entry = |title: &str, description: &str, command| Item {
        title: title.to_owned(),
        description: description.to_owned(),
        path: None,
        command,
        hotkey: None,
    };
    let mut menu = Vec::new();
    if let Command::Source(source) = &item.command {
        menu.push(entry(
            "Run",
            &source.shell_cmd,
            Command::Source(source.clone()),
        ));
    }
    let copy = |what: &str, value: &str| {
        entry(
            &format!("Copy {what}"),
            value,
            Command::CopyText(value.to_owned()),
        )
    };
    menu.push(copy("Title", &row.item.title));
    if let Some(url) = &row.item.url {
        menu.push(copy("URL", url));
    }
    if let Some(id) = &row.item.id {
        menu.push(copy("ID", id));
    }
    state.items = menu;
    state.selected = 0;
    state.visible_offset = 0;
    state.mode = AppMode::SourceMenu {
        title: format!("{} \u{b7} {}", row.def.title, row.item.title),
        row: Box::new(row),
    };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(name: &str, prefix: Option<&str>) -> Arc<SourceDef> {
        Arc::new(SourceDef {
            name: name.into(),
            title: name.to_uppercase(),
            tag: name.into(),
            color: None,
            list_cmd: "x".into(),
            action: Some("ssh \"$ID\"".into()),
            preview_cmd: None,
            refresh: 0,
            prefix: prefix.map(str::to_owned),
            mix: false,
            shell: "sh".into(),
        })
    }

    #[test]
    fn prefix_routing() {
        let defs = [
            def("ssh", Some("ssh")),
            def("tmux", Some("t")),
            def("x", None),
        ];
        assert_eq!(route("ssh host", &defs), None);
        assert_eq!(route("#x", &defs), None);
        let r = route(";", &defs).unwrap();
        assert_eq!((r.sources, r.query, r.source), (vec![0, 1, 2], "", None));
        let r = route(";ssh stag", &defs).unwrap();
        assert_eq!(
            (r.sources, r.query, r.source),
            (vec![0], "stag", Some("SSH".into()))
        );
        let r = route(";t ", &defs).unwrap();
        assert_eq!((r.sources, r.query), (vec![1], ""));
        // Not a prefix (yet): all sources, the whole text
        assert_eq!(route(";ssh", &defs).unwrap().sources.len(), 3);
        let r = route(";stag ing", &defs).unwrap();
        assert_eq!((r.sources.len(), r.query), (3, "stag ing"));
    }

    #[test]
    fn items_with_and_without_path() {
        let d = def("ssh", None);
        let host = khala_core::sources::parse_line(r#"{"title":"db","id":"h1"}"#).unwrap();
        let item = to_item(&d, &host);
        let Command::Source(cmd) = &item.command else {
            panic!("{:?}", item.command)
        };
        assert_eq!(cmd.key, "source:ssh:h1");
        assert_eq!(cmd.command_line(), "ssh h1");

        let mut file = khala_core::sources::parse_line(r#"{"title":"p","path":"/w/p"}"#).unwrap();
        assert_eq!(to_item(&d, &file).command, Command::OpenFile("/w/p".into()));
        file.is_dir = true;
        let item = to_item(&d, &file);
        assert_eq!(item.command, Command::OpenDirectory("/w/p".into()));
        assert_eq!(item.path.as_deref(), Some(std::path::Path::new("/w/p")));

        let bare = SourceDef {
            action: None,
            ..(*d).clone()
        };
        let mark = khala_core::sources::parse_line(r#"{"title":"m","url":"https://x"}"#).unwrap();
        let Command::Source(cmd) = to_item(&bare, &mark).command else {
            panic!()
        };
        assert!(cmd.command_line().contains("https://x"));
        let plain = khala_core::sources::parse_line(r#"{"title":"t"}"#).unwrap();
        assert_eq!(
            to_item(&bare, &plain).command,
            Command::CopyText("t".into())
        );
    }
}
