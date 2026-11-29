//! Tests for `actions` (items and commands that are safe to run).

use khala_core::actions::*;
use khala_core::config::{ActionType, Color, Config, CustomActionDef, Theme};
use khala_core::keys::{Key, KeyCombo, Modifiers};
use std::path::{Path, PathBuf};

fn color(v: f32) -> Color {
    Color {
        r: v,
        g: v,
        b: v,
        a: 1.0,
    }
}

fn test_config(custom_actions: Vec<CustomActionDef>) -> Config {
    Config {
        width_ratio: 0.5,
        height_ratio: 0.5,
        x_position: 0.5,
        y_position: 0.2,
        font_name: "sans".into(),
        font_size: 12,
        theme_name: "t".into(),
        theme: Theme {
            input_background: color(0.1),
            background: color(0.2),
            border: color(0.3),
            text: color(0.4),
            selection: color(0.5),
            selection_text: color(0.6),
            description: color(0.7),
            selection_description: color(0.8),
        },
        editor: "myeditor".into(),
        file_manager: "myfm".into(),
        default_shell: "mysh".into(),
        quit_on_action: true,
        frecency: true,
        background_mode: false,
        hotkey: KeyCombo::new(Key::Space, Modifiers::ALT),
        quit_hotkey: KeyCombo::new(Key::Escape, Modifiers::NONE),
        index_roots: Default::default(),
        ignore_dirs: Default::default(),
        ignore_dir_names: Default::default(),
        custom_actions,
        sources: Vec::new(),
        config_path: PathBuf::new(),
    }
}

fn def(title: &str, action_type: ActionType, shell: Option<&str>) -> CustomActionDef {
    CustomActionDef {
        title: title.into(),
        description: format!("{title} desc"),
        shell_cmd: format!("echo {title}"),
        action_type,
        stdout_to_clipboard: title == "Clip",
        shell: shell.map(String::from),
        hotkey: (title == "Hot").then(|| KeyCombo::new(Key::Letter('h'), Modifiers::ALT)),
    }
}

fn custom_defs() -> Vec<CustomActionDef> {
    vec![
        def("F1", ActionType::File, None),
        def("D1", ActionType::Directory, Some("zsh")),
        def("U1", ActionType::Utility, None),
        def("Hot", ActionType::File, None),
        def("Clip", ActionType::Utility, None),
    ]
}

fn titles(items: &[Item]) -> Vec<&str> {
    items.iter().map(|i| i.title.as_str()).collect()
}

#[test]
fn file_actions() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "x").unwrap();
    let items = make_file_actions(&file, &test_config(custom_defs()));
    assert_eq!(
        titles(&items),
        [
            "Open File",
            "Remove File",
            "Copy Path to Clipboard",
            "Copy Content to Clipboard",
            "Open Containing Folder",
            "F1",
            "Hot"
        ]
    );
    assert_eq!(items[0].description, "myeditor");
    assert_eq!(items[0].command, Command::OpenFile(file.clone()));
    assert_eq!(items[1].command, Command::RemoveFile(file.clone()));
    assert_eq!(
        items[2].hotkey,
        Some(KeyCombo::new(Key::Letter('c'), Modifiers::CTRL))
    );
    assert_eq!(
        items[3].hotkey,
        Some(KeyCombo::new(
            Key::Letter('c'),
            Modifiers::CTRL | Modifiers::SHIFT
        ))
    );
    assert_eq!(
        items[3].command,
        Command::CopyContentToClipboard(file.clone())
    );
    assert_eq!(
        items[4].command,
        Command::OpenDirectory(tmp.path().to_path_buf())
    );
    assert_eq!(
        items[4].hotkey,
        Some(KeyCombo::new(Key::Enter, Modifiers::CTRL))
    );
    assert!(items.iter().all(|i| i.path.is_none()));
    // custom: path filled in, default shell, own hotkey
    assert_eq!(
        items[5].command,
        Command::Custom(CustomCommand {
            path: Some(file.clone()),
            shell_cmd: "echo F1".into(),
            shell: "mysh".into(),
            stdout_to_clipboard: false,
        })
    );
    assert_eq!(items[5].description, "F1 desc");
    assert_eq!(
        items[6].hotkey,
        Some(KeyCombo::new(Key::Letter('h'), Modifiers::ALT))
    );
}

#[test]
fn directory_actions() {
    let tmp = tempfile::tempdir().unwrap();
    let items = make_file_actions(tmp.path(), &test_config(custom_defs()));
    assert_eq!(
        titles(&items),
        [
            "Open Directory",
            "Remove Directory",
            "Remove Directory Recursive",
            "Copy Path to Clipboard",
            "D1"
        ]
    );
    assert_eq!(items[0].description, "myfm");
    assert_eq!(
        items[0].command,
        Command::OpenDirectory(tmp.path().to_path_buf())
    );
    assert_eq!(
        items[2].command,
        Command::RemoveFileRecursive(tmp.path().to_path_buf())
    );
    assert_eq!(items[3].hotkey.unwrap().modifiers, Modifiers::CTRL);
    let Command::Custom(custom) = &items[4].command else {
        panic!("not a custom command");
    };
    assert_eq!(custom.shell, "zsh");
    assert_eq!(custom.path.as_deref(), Some(tmp.path()));
}

#[test]
fn path_without_parent_has_no_containing_folder_entry() {
    let items = make_file_actions(Path::new("rel.txt"), &test_config(vec![]));
    assert_eq!(
        titles(&items),
        [
            "Open File",
            "Remove File",
            "Copy Path to Clipboard",
            "Copy Content to Clipboard"
        ]
    );
}

#[test]
fn global_action_list() {
    let items = global_actions(&test_config(custom_defs()));
    assert_eq!(
        titles(&items),
        [
            "Reload Index",
            "Copy ISO Timestamp",
            "Copy Unix Timestamp",
            "Copy UUID",
            "U1",
            "Clip"
        ]
    );
    assert_eq!(items[0].description, "Start a fresh filesystem scan");
    assert_eq!(items[1].description, "Copy current time in ISO 8601 format");
    assert_eq!(
        items[2].description,
        "Copy current Unix timestamp (seconds since epoch)"
    );
    assert_eq!(items[3].description, "Generate and copy a new UUID v4");
    assert_eq!(
        items[5].command,
        Command::Custom(CustomCommand {
            path: None,
            shell_cmd: "echo Clip".into(),
            shell: "mysh".into(),
            stdout_to_clipboard: true,
        })
    );
    assert!(items.iter().all(|i| i.hotkey.is_none()));
}

#[test]
fn iso_timestamps() {
    assert_eq!(iso_timestamp(0), "1970-01-01T00:00:00Z");
    assert_eq!(iso_timestamp(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(iso_timestamp(1_700_000_000), "2023-11-14T22:13:20Z");
    assert_eq!(iso_timestamp(-1), "1969-12-31T23:59:59Z");
}

#[test]
fn uuid_format() {
    assert_eq!(uuid_v4([0xff; 16]), "ffffffff-ffff-4fff-bfff-ffffffffffff");
    assert_eq!(uuid_v4([0; 16]), "00000000-0000-4000-8000-000000000000");
    let uuid = uuid_v4([0x5a; 16]);
    let parts: Vec<_> = uuid.split('-').collect();
    assert_eq!(
        parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12]
    );
    assert!(parts[2].starts_with('4'));
    assert!("89ab".contains(parts[3].chars().next().unwrap()));
}

#[test]
fn simple_commands() {
    let config = test_config(vec![]);
    assert_eq!(process_command(&Command::Noop, &config), Ok(None));
    assert_eq!(
        process_command(&Command::ReloadIndex, &config),
        Ok(Some(Effect::ReloadIndex))
    );
}

#[test]
fn remove_file_and_directory() {
    let config = test_config(vec![]);
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f");
    std::fs::write(&file, "x").unwrap();
    assert_eq!(
        process_command(&Command::RemoveFile(file.clone()), &config),
        Ok(None)
    );
    assert!(!file.exists());
    // removing again is not an error (C++ fs::remove)
    assert_eq!(
        process_command(&Command::RemoveFile(file), &config),
        Ok(None)
    );

    let dir = tmp.path().join("d");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/x"), "x").unwrap();
    // non-empty directory: plain remove fails, recursive works
    assert!(process_command(&Command::RemoveFile(dir.clone()), &config).is_err());
    assert!(dir.exists());
    assert_eq!(
        process_command(&Command::RemoveFileRecursive(dir.clone()), &config),
        Ok(None)
    );
    assert!(!dir.exists());
}

#[test]
fn copy_content_of_missing_file_is_an_error() {
    let config = test_config(vec![]);
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("nope.txt");
    let err = process_command(&Command::CopyContentToClipboard(missing), &config).unwrap_err();
    assert!(err.starts_with("Could not read file: "), "{err}");
}

#[test]
fn empty_custom_command_is_an_error() {
    let cmd = Command::Custom(CustomCommand {
        path: None,
        shell_cmd: String::new(),
        shell: "sh".into(),
        stdout_to_clipboard: false,
    });
    assert_eq!(
        process_command(&cmd, &test_config(vec![])),
        Err("Custom command is empty".to_string())
    );
}
