//! What the app remembers of the user's picks, for frecency ranking
//! (`khala_core::frecency`): which key an item is remembered by, and the
//! pick log with the boosts derived from it.

use crate::state::AppMode;
use khala_core::actions::{Command, Item};
use khala_core::frecency::{self, Boosts, PickLog};
use std::path::PathBuf;
use std::sync::Arc;

/// The key `item` is remembered by in `mode`: files and directories by
/// path, applications and commands by their title. `None` for items that
/// aren't remembered (errors, the actions of the context menu).
pub fn item_key(mode: &AppMode, item: &Item) -> Option<String> {
    match mode {
        AppMode::FileSearch { .. }
        | AppMode::ContentSearch { .. }
        | AppMode::SymbolSearch { .. }
        | AppMode::GitLens { .. }
        | AppMode::SourceSearch { .. } => item.path.as_deref().and_then(frecency::file_key),
        AppMode::ContextMenu { selected_file, .. } => frecency::file_key(selected_file),
        AppMode::AppSearch { .. } => Some(frecency::app_key(&item.title)),
        AppMode::CommandSearch { .. } => Some(frecency::command_key(&item.title)),
        // A source item without a path has its key in `State::item_key`
        AppMode::SourceMenu { .. } | AppMode::Error => None,
    }
}

/// The key a run `command` counts as a pick of: whatever it opens (also
/// from the context menu), or the application or command whose item it is.
/// Destructive and clipboard actions don't count. The item is the selected
/// one if it runs `command` (two apps may launch the same way), else the
/// first that does.
pub fn command_key(
    command: &Command,
    mode: &AppMode,
    items: &[Item],
    selected: usize,
) -> Option<String> {
    match command {
        Command::OpenFile(path)
        | Command::OpenFileAt { path, .. }
        | Command::OpenDirectory(path) => frecency::file_key(path),
        _ if matches!(
            mode,
            AppMode::AppSearch { .. } | AppMode::CommandSearch { .. }
        ) =>
        {
            items
                .get(selected)
                .filter(|item| item.command == *command)
                .or_else(|| items.iter().find(|item| item.command == *command))
                .and_then(|item| item_key(mode, item))
        }
        _ => None,
    }
}

/// The pick log and the boosts it gives right now
pub(crate) struct Picks {
    path: PathBuf,
    log: PickLog,
    boosts: Option<Arc<Boosts>>,
    /// Gets no boost, see [`Picks::without_boost`]
    unboosted: Option<String>,
}

impl Picks {
    pub fn load(path: PathBuf) -> Self {
        let mut picks = Self {
            path,
            log: PickLog::new(),
            boosts: None,
            unboosted: None,
        };
        picks.reload();
        picks
    }

    /// Reads the log again (another khala may have added picks) and
    /// recomputes the boosts for the current time
    pub fn reload(&mut self) {
        self.set_log(PickLog::load(&self.path));
    }

    /// Ranks `key` like it was never picked. A directory jumper does this
    /// for the directory it's started in: going there is pointless, yet as
    /// the most recent visit it would come first.
    pub fn without_boost(mut self, key: String) -> Self {
        self.unboosted = Some(key);
        let log = std::mem::take(&mut self.log);
        self.set_log(log);
        self
    }

    fn set_log(&mut self, log: PickLog) {
        let now = frecency::now();
        self.boosts = Boosts::new(
            log.iter()
                .filter(|(key, _)| self.unboosted.as_deref() != Some(*key))
                .map(|(key, entry)| (key.as_bytes(), frecency::boost(entry.frecency(now)))),
        )
        .map(Arc::new);
        self.log = log;
    }

    pub fn boosts(&self) -> Option<Arc<Boosts>> {
        self.boosts.clone()
    }

    /// `score` plus the boost for `key()`; the key is only built if there
    /// are any boosts
    pub fn apply(&self, key: impl FnOnce() -> String, score: f32) -> f32 {
        match &self.boosts {
            Some(boosts) => boosts.apply(key().as_bytes(), score),
            None => score,
        }
    }

    pub fn record(&mut self, key: &str) {
        let (log, saved) = frecency::record_in_file(&self.path, key, frecency::now());
        self.report(saved);
        self.set_log(log);
    }

    /// Whether `key` was remembered
    pub fn forget(&mut self, key: &str) -> bool {
        let known = self.log.get(key).is_some();
        let (log, saved) = frecency::forget_in_file(&self.path, key);
        self.report(saved);
        self.set_log(log);
        known
    }

    pub fn is_known(&self, key: &str) -> bool {
        self.log.get(key).is_some()
    }

    fn report(&self, saved: std::io::Result<()>) {
        if let Err(e) = saved {
            eprintln!("Could not write the pick log {}: {e}", self.path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khala_core::actions::CustomCommand;

    fn item(title: &str, path: Option<&str>, command: Command) -> Item {
        Item {
            title: title.into(),
            description: String::new(),
            path: path.map(PathBuf::from),
            command,
            hotkey: None,
        }
    }

    #[test]
    fn keys_by_mode() {
        let q = String::new;
        let file = item("f", Some("/a/b"), Command::OpenFile("/a/b".into()));
        assert_eq!(
            item_key(&AppMode::FileSearch { query: q() }, &file).as_deref(),
            Some("/a/b")
        );
        assert_eq!(
            item_key(&AppMode::AppSearch { query: q() }, &file).as_deref(),
            Some("app:f")
        );
        assert_eq!(
            item_key(&AppMode::CommandSearch { query: q() }, &file).as_deref(),
            Some("command:f")
        );
        let menu = AppMode::ContextMenu {
            title: "x".into(),
            selected_file: "/x".into(),
        };
        assert_eq!(item_key(&menu, &file).as_deref(), Some("/x"));
        assert_eq!(item_key(&AppMode::Error, &file), None);
    }

    #[test]
    fn commands_count_as_picks_of_what_they_open() {
        let run = Command::Custom(CustomCommand {
            path: None,
            shell_cmd: "firefox".into(),
            shell: "sh".into(),
            stdout_to_clipboard: false,
        });
        let items = [item("Firefox", None, run.clone())];
        let apps = AppMode::AppSearch {
            query: String::new(),
        };
        assert_eq!(
            command_key(&run, &apps, &items, 0).as_deref(),
            Some("app:Firefox")
        );
        let files = AppMode::FileSearch {
            query: String::new(),
        };
        assert_eq!(command_key(&run, &files, &items, 0), None);
        assert_eq!(
            command_key(&Command::OpenDirectory("/d".into()), &files, &[], 0).as_deref(),
            Some("/d")
        );
        assert_eq!(
            command_key(&Command::RemoveFile("/d".into()), &files, &[], 0),
            None
        );
    }

    #[test]
    fn an_unboosted_key_ranks_like_it_was_never_picked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pick_log.txt");
        for key in ["/here", "/there"] {
            frecency::record_in_file(&path, key, frecency::now())
                .1
                .unwrap();
        }
        let picks = Picks::load(path).without_boost("/here".into());
        assert_eq!(picks.apply(|| "/here".into(), 1.0), 1.0);
        assert!(picks.apply(|| "/there".into(), 1.0) > 1.0);
        // Still known, so ctrl+x can forget it
        assert!(picks.is_known("/here"));
    }
}
