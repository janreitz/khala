//! Config goldens (C++ reference output, Unix paths) and shipped
//! themes/commands.

use khala_core::config::{Theme, load_config_from, load_theme, parse_color};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

#[test]
fn shipped_themes_load_completely() {
    let dir = repo_root().join("themes");
    let mut count = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("ini") {
            continue;
        }
        count += 1;
        let name = path.file_stem().unwrap().to_str().unwrap();
        let theme = load_theme(name, std::slice::from_ref(&dir)).unwrap();
        // Every key must be present and parse
        let text = std::fs::read_to_string(&path).unwrap();
        let mut keys = 0;
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            if let Some((k, v)) = line.split_once('=') {
                assert!(k.ends_with("_color"), "{name}: unexpected key {k}");
                assert!(parse_color(v).is_some(), "{name}: bad color {v}");
                keys += 1;
            }
        }
        assert_eq!(keys, 8, "{name}");
        let _: Theme = theme;
    }
    assert!(count >= 6);
}

#[test]
fn shipped_commands_load_without_warnings() {
    let root = repo_root();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.ini");
    let r = load_config_from(&path, &root);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let files = std::fs::read_dir(root.join("commands"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .and_then(|e| e.to_str())
                == Some("ini")
        })
        .count();
    assert_eq!(r.config.custom_actions.len(), files);
    assert!(files >= 3);
}

#[test]
fn missing_config_is_created_with_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sub").join("config.ini");
    let r = load_config_from(&path, tmp.path());
    assert!(path.exists());
    assert!(r.warnings.is_empty());
    assert_eq!(r.config.config_path, path);
    let reloaded = load_config_from(&path, tmp.path());
    assert_eq!(reloaded.config, r.config);
}

#[test]
fn frecency_is_on_by_default_and_only_saved_when_off() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.ini");
    let r = load_config_from(&path, tmp.path());
    assert!(r.config.frecency);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("frecency"));

    let mut config = r.config;
    config.frecency = false;
    config.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("\nfrecency=false\n"), "{text}");
    let reloaded = load_config_from(&path, tmp.path()).config;
    assert!(!reloaded.frecency);
    assert_eq!(reloaded, config);
}

#[cfg(unix)]
mod goldens {
    use super::*;
    use khala_core::config::{Color, Config};
    use khala_core::keys::KeyCombo;
    use std::fmt::Write as _;

    fn color(c: Color) -> String {
        format!("{},{},{},{}", c.r, c.g, c.b, c.a)
    }

    /// Same layout as the golden `.parsed` files
    fn dump(cfg: &Config, warnings: &[String]) -> Vec<String> {
        let mut o = Vec::new();
        let c = &cfg.theme;
        o.push(format!("width_ratio={}", cfg.width_ratio));
        o.push(format!("height_ratio={}", cfg.height_ratio));
        o.push(format!("x_position={}", cfg.x_position));
        o.push(format!("y_position={}", cfg.y_position));
        o.push(format!("font_name={}", cfg.font_name));
        o.push(format!("font_size={}", cfg.font_size));
        o.push(format!("theme={}", cfg.theme_name));
        o.push(format!(
            "color.input_background={}",
            color(c.input_background)
        ));
        o.push(format!("color.background={}", color(c.background)));
        o.push(format!("color.border={}", color(c.border)));
        o.push(format!("color.text={}", color(c.text)));
        o.push(format!("color.selection={}", color(c.selection)));
        o.push(format!("color.selection_text={}", color(c.selection_text)));
        o.push(format!("color.description={}", color(c.description)));
        o.push(format!(
            "color.selection_description={}",
            color(c.selection_description)
        ));
        o.push(format!("editor={}", cfg.editor));
        o.push(format!("file_manager={}", cfg.file_manager));
        o.push(format!("default_shell={}", cfg.default_shell));
        o.push(format!("quit_on_action={}", cfg.quit_on_action));
        o.push(format!("background_mode={}", cfg.background_mode));
        o.push(format!("hotkey={}", cfg.hotkey));
        o.push(format!("quit_hotkey={}", cfg.quit_hotkey));
        for r in &cfg.index_roots {
            o.push(format!("index_root={}", r.display()));
        }
        for r in &cfg.ignore_dirs {
            o.push(format!("ignore_dir={}", r.display()));
        }
        for n in &cfg.ignore_dir_names {
            o.push(format!("ignore_dir_name={n}"));
        }
        for a in &cfg.custom_actions {
            let ty = match a.action_type {
                khala_core::config::ActionType::File => "file",
                khala_core::config::ActionType::Directory => "directory",
                khala_core::config::ActionType::Utility => "utility",
            };
            let mut s = format!(
                "custom_action={}|{}|{}|{}|{}|{}|",
                a.title,
                a.description,
                a.shell_cmd,
                ty,
                a.stdout_to_clipboard,
                a.shell.as_deref().unwrap_or("")
            );
            if let Some(h) = a.hotkey {
                write!(s, "{h}").unwrap();
            }
            o.push(s);
        }
        for w in warnings {
            o.push(format!("warning={w}"));
        }
        o
    }

    fn close(a: &str, b: &str) -> bool {
        let pa: Vec<&str> = a.split(',').collect();
        let pb: Vec<&str> = b.split(',').collect();
        pa.len() == pb.len()
            && pa
                .iter()
                .zip(&pb)
                .all(|(x, y)| match (x.parse::<f64>(), y.parse::<f64>()) {
                    (Ok(x), Ok(y)) => (x - y).abs() < 1e-6,
                    _ => x == y,
                })
    }

    fn compare(name: &str, got: Vec<String>, expected: &str, home: &str) {
        let mut want: Vec<String> = expected
            .lines()
            .map(|l| l.replace("${HOME}", home))
            .collect();
        let mut got = got;
        // The C++ order of custom actions is unspecified (unordered_map)
        for v in [&mut got, &mut want] {
            let (actions, rest): (Vec<_>, Vec<_>) = std::mem::take(v)
                .into_iter()
                .partition(|l| l.starts_with("custom_action="));
            let mut actions = actions;
            actions.sort();
            // Keep actions before warnings
            let split = rest
                .iter()
                .position(|l| l.starts_with("warning="))
                .unwrap_or(rest.len());
            let mut merged = rest[..split].to_vec();
            merged.extend(actions);
            merged.extend_from_slice(&rest[split..]);
            *v = merged;
        }
        assert_eq!(
            got.len(),
            want.len(),
            "{name}\n got: {got:#?}\nwant: {want:#?}"
        );
        for (g, w) in got.iter().zip(&want) {
            let numeric = g.split_once('=').is_some_and(|(k, _)| {
                k.starts_with("color.")
                    || matches!(
                        k,
                        "width_ratio" | "height_ratio" | "x_position" | "y_position"
                    )
            });
            if numeric {
                let (gk, gv) = g.split_once('=').unwrap();
                let (wk, wv) = w.split_once('=').unwrap();
                assert!(gk == wk && close(gv, wv), "{name}: {g} != {w}");
            } else {
                assert_eq!(g, w, "{name}");
            }
        }
    }

    fn golden_dir() -> PathBuf {
        repo_root().join("rust/goldens/config")
    }

    fn home_strings() -> (String, String) {
        let root = Config::default_index_roots().into_iter().next().unwrap();
        let plain = root.display().to_string();
        let canon = root.canonicalize().unwrap().display().to_string();
        (plain, canon)
    }

    #[test]
    fn goldens_parse_and_save() {
        let golden = golden_dir();
        let (home, home_canon) = home_strings();
        let mut n = 0;
        for entry in std::fs::read_dir(golden.join("inputs")).unwrap() {
            let input = entry.unwrap().path();
            let name = input.file_stem().unwrap().to_str().unwrap().to_owned();
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("config.ini");
            std::fs::copy(&input, &path).unwrap();
            let r = load_config_from(&path, &repo_root());

            let expected = std::fs::read_to_string(golden.join(format!("{name}.parsed"))).unwrap();
            compare(&name, dump(&r.config, &r.warnings), &expected, &home);

            let saved = tmp.path().join("saved.ini");
            r.config.save(&saved).unwrap();
            let want = std::fs::read_to_string(golden.join(format!("{name}.saved.ini")))
                .unwrap()
                .replace("${HOME}", &home_canon);
            assert_eq!(
                std::fs::read_to_string(&saved).unwrap(),
                want,
                "{name} saved"
            );
            n += 1;
        }
        assert!(n >= 5);
    }

    #[test]
    fn golden_missing() {
        let golden = golden_dir();
        let (home, home_canon) = home_strings();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.ini");
        let r = load_config_from(&path, &repo_root());
        let expected = std::fs::read_to_string(golden.join("missing.parsed")).unwrap();
        compare("missing", dump(&r.config, &r.warnings), &expected, &home);
        let want = std::fs::read_to_string(golden.join("missing.created.ini"))
            .unwrap()
            .replace("${HOME}", &home_canon);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), want);
    }

    #[test]
    fn hotkey_text_round_trips_through_save() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.ini");
        let cfg = Config {
            hotkey: "ctrl+shift+win+f5".parse::<KeyCombo>().unwrap(),
            width_ratio: 1.0 / 3.0,
            ..Config::default()
        };
        cfg.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("hotkey=Ctrl+Shift+Super+F5\n"));
        assert!(text.contains("width_ratio=0.333333\n"));
        let back = load_config_from(&path, tmp.path()).config;
        assert_eq!(back.hotkey, cfg.hotkey);
    }
}
