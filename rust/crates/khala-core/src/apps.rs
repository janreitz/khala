//! Installed applications, for app search (`!` prefix).
//!
//! Ports `scan_app_infos` from `src/utility_linux.cpp` (freedesktop
//! `.desktop` files in the XDG data dirs) and `src/utility_win32.cpp` (Start
//! Menu shortcuts). Same filtering (hidden/NoDisplay entries etc.) and same
//! handling of `Exec` field codes as the C++.
//!
//! Linux, as in the C++: only the `[Desktop Entry]` group, keys are matched
//! exactly (so `Name[de]` is ignored and the plain `Name` is used), values are
//! not trimmed, only regular files directly inside an `applications`
//! directory are read (no subdirectories), entries need `Type=Application`,
//! `Name` and `Exec`, and `Hidden=true`/`NoDisplay=true` are skipped. The
//! `Exec` value is cut at the first ` %` (`%U`, `%f`, ...).
//!
//! Deviations: the search dirs follow the XDG spec (`XDG_DATA_HOME`,
//! `XDG_DATA_DIRS`, plus the C++'s fixed `/usr/share` and `/usr/local/share`)
//! instead of listing the user dir twice, and a `.desktop` file name found in
//! an earlier directory hides the same name in later ones (user overrides
//! system, as the spec says), so no duplicate entries.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationInfo {
    pub name: String,
    pub description: String,
    /// Shell command that launches the app
    pub exec_command: String,
    /// The `.desktop` file or shortcut it came from
    pub app_info_path: PathBuf,
}

pub fn scan_app_infos() -> Vec<ApplicationInfo> {
    sys::scan_app_infos()
}

/// Parses the `[Desktop Entry]` group like the C++ `parse_desktop_file`:
/// later duplicate keys win.
fn parse_desktop_entry(text: &str) -> std::collections::HashMap<&str, &str> {
    let mut entries = std::collections::HashMap::new();
    let mut in_entry = false;
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            entries.insert(key, value);
        }
    }
    entries
}

/// `Some` if the file describes a launchable application
fn parse_desktop_file(text: &str, path: &Path) -> Option<ApplicationInfo> {
    let entries = parse_desktop_entry(text);
    if entries.get("Type") != Some(&"Application") {
        return None;
    }
    if entries.get("NoDisplay") == Some(&"true") || entries.get("Hidden") == Some(&"true") {
        return None;
    }
    let name = *entries.get("Name")?;
    let exec = *entries.get("Exec")?;
    let exec_command = match exec.find(" %") {
        Some(pos) => &exec[..pos],
        None => exec,
    };
    Some(ApplicationInfo {
        name: name.to_string(),
        description: entries.get("Comment").copied().unwrap_or("").to_string(),
        exec_command: exec_command.to_string(),
        app_info_path: path.to_path_buf(),
    })
}

/// Reads `*.desktop` files directly inside each of `dirs`, in order. Files
/// whose name was already seen in an earlier dir are skipped.
fn scan_desktop_dirs(dirs: &[PathBuf]) -> Vec<ApplicationInfo> {
    let mut apps = Vec::new();
    let mut seen_dirs = HashSet::new();
    let mut seen_names = HashSet::new();
    for dir in dirs {
        if !seen_dirs.insert(dir.clone()) {
            continue;
        }
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = read_dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "desktop") && p.is_file())
            .collect();
        files.sort();
        for path in files {
            let Some(file_name) = path.file_name() else {
                continue;
            };
            if !seen_names.insert(file_name.to_os_string()) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            if let Some(app) = parse_desktop_file(&String::from_utf8_lossy(&bytes), &path) {
                apps.push(app);
            }
        }
    }
    apps
}

/// Application directories in priority order (XDG, so Unix only:
/// `XDG_DATA_DIRS` is `:`-separated, which `split_paths` only does there)
#[cfg(unix)]
fn desktop_search_dirs(
    data_home: Option<PathBuf>,
    data_dirs: Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = data_home {
        dirs.push(home.join("applications"));
    }
    match data_dirs.filter(|d| !d.is_empty()) {
        Some(list) => dirs.extend(std::env::split_paths(&list).map(|d| d.join("applications"))),
        None => dirs.extend(
            ["/usr/local/share", "/usr/share"]
                .iter()
                .map(|d| Path::new(d).join("applications")),
        ),
    }
    for fixed in ["/usr/share", "/usr/local/share"] {
        dirs.push(Path::new(fixed).join("applications"));
    }
    dirs
}

/// `.lnk` files below `dir`, recursively (the Start Menu has subfolders)
fn find_shortcuts(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = read_dir.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            find_shortcuts(&path, out);
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            out.push(path);
        }
    }
}

#[cfg(unix)]
mod sys {
    use super::*;

    pub fn scan_app_infos() -> Vec<ApplicationInfo> {
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| crate::platform::home_dir().map(|h| h.join(".local/share")));
        scan_desktop_dirs(&desktop_search_dirs(
            data_home,
            std::env::var_os("XDG_DATA_DIRS"),
        ))
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_CommonPrograms, FOLDERID_Programs, IShellLinkW, KNOWN_FOLDER_FLAG,
        SHGetKnownFolderPath, SLGP_UNCPRIORITY, ShellLink,
    };
    use windows::core::{GUID, HSTRING, Interface};

    fn from_wide(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    /// Name is the shortcut's file stem, the "exec command" is its target
    fn parse_shortcut(path: &Path) -> Option<ApplicationInfo> {
        // SAFETY: COM calls on interfaces created here; buffers are sized as
        // the APIs require.
        unsafe {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            let file: IPersistFile = link.cast().ok()?;
            file.Load(&HSTRING::from(path.as_os_str()), STGM_READ)
                .ok()?;
            let mut target = [0u16; 260];
            let mut find_data = WIN32_FIND_DATAW::default();
            link.GetPath(&mut target, &mut find_data, SLGP_UNCPRIORITY.0 as u32)
                .ok()?;
            let target = from_wide(&target);
            if target.is_empty() {
                return None;
            }
            let mut description = [0u16; 1024];
            let _ = link.GetDescription(&mut description);
            Some(ApplicationInfo {
                name: path.file_stem()?.to_string_lossy().into_owned(),
                description: from_wide(&description),
                exec_command: target,
                app_info_path: path.to_path_buf(),
            })
        }
    }

    fn known_folder(id: &GUID) -> Option<PathBuf> {
        // SAFETY: the returned string is copied and freed with CoTaskMemFree.
        unsafe {
            let ptr = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
            let path = PathBuf::from(String::from_utf16_lossy(ptr.as_wide()));
            CoTaskMemFree(Some(ptr.as_ptr().cast()));
            Some(path)
        }
    }

    pub fn scan_app_infos() -> Vec<ApplicationInfo> {
        let mut shortcuts = Vec::new();
        for id in [&FOLDERID_Programs, &FOLDERID_CommonPrograms] {
            if let Some(dir) = known_folder(id) {
                find_shortcuts(&dir, &mut shortcuts);
            }
        }
        // SAFETY: balanced with CoUninitialize below when initialization
        // succeeded (S_FALSE, already initialized, also needs the call).
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        let apps = shortcuts.iter().filter_map(|p| parse_shortcut(p)).collect();
        if initialized {
            // SAFETY: see above.
            unsafe { CoUninitialize() };
        }
        apps
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn parses_a_normal_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write(
            tmp.path(),
            "editor.desktop",
            "[Desktop Entry]\nType=Application\nName=Editor\nName[de]=Bearbeiter\n\
             Comment=Edits text\nExec=editor --new-window %U\nIcon=editor\n\n\
             [Desktop Action new]\nName=New Window\nExec=editor --other\n",
        );
        let apps = scan_desktop_dirs(&[tmp.path().to_path_buf()]);
        assert_eq!(
            apps,
            vec![ApplicationInfo {
                name: "Editor".into(),
                description: "Edits text".into(),
                exec_command: "editor --new-window".into(),
                app_info_path: path,
            }]
        );
    }

    #[test]
    fn filters_like_the_cpp() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        write(
            d,
            "hidden.desktop",
            "[Desktop Entry]\nType=Application\nName=H\nExec=h\nHidden=true\n",
        );
        write(
            d,
            "nodisplay.desktop",
            "[Desktop Entry]\nType=Application\nName=N\nExec=n\nNoDisplay=true\n",
        );
        write(
            d,
            "link.desktop",
            "[Desktop Entry]\nType=Link\nName=L\nURL=http://x\n",
        );
        write(
            d,
            "noexec.desktop",
            "[Desktop Entry]\nType=Application\nName=X\n",
        );
        write(
            d,
            "noname.desktop",
            "[Desktop Entry]\nType=Application\nExec=x\n",
        );
        write(d, "notype.desktop", "[Desktop Entry]\nName=T\nExec=t\n");
        write(
            d,
            "other-group.desktop",
            "[Other]\nType=Application\nName=O\nExec=o\n",
        );
        write(
            d,
            "readme.txt",
            "[Desktop Entry]\nType=Application\nName=R\nExec=r\n",
        );
        write(
            d,
            "shown.desktop",
            "# comment\n[Desktop Entry]\nType=Application\nName=Shown\nExec=shown\nNoDisplay=false\n",
        );
        fs::create_dir(d.join("sub.desktop")).unwrap();
        write(
            &d.join("subdir"),
            "nested.desktop",
            "[Desktop Entry]\nType=Application\nName=Nested\nExec=n\n",
        );
        let apps = scan_desktop_dirs(&[d.to_path_buf()]);
        let names: Vec<_> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Shown"]);
        assert_eq!(apps[0].description, "");
    }

    #[test]
    fn exec_field_codes() {
        let parse = |exec: &str| {
            parse_desktop_file(
                &format!("[Desktop Entry]\nType=Application\nName=A\nExec={exec}\n"),
                Path::new("a.desktop"),
            )
            .unwrap()
            .exec_command
        };
        assert_eq!(parse("app %f"), "app");
        assert_eq!(parse("app --flag %u extra"), "app --flag");
        assert_eq!(parse("app"), "app");
        assert_eq!(parse("env A=1 app --x=y"), "env A=1 app --x=y");
        assert_eq!(parse("\"/opt/my app/run\" %F"), "\"/opt/my app/run\"");
    }

    #[test]
    fn later_keys_win_and_crlf_is_tolerated() {
        let app = parse_desktop_file(
            "[Desktop Entry]\r\nType=Application\r\nName=First\r\nName=Second\r\nExec=x\r\n",
            Path::new("a.desktop"),
        )
        .unwrap();
        assert_eq!(app.name, "Second");
        assert_eq!(app.exec_command, "x");
    }

    #[test]
    fn earlier_dir_overrides_and_duplicate_dirs_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let user = tmp.path().join("user");
        let system = tmp.path().join("system");
        write(
            &user,
            "a.desktop",
            "[Desktop Entry]\nType=Application\nName=User A\nExec=ua\n",
        );
        write(
            &system,
            "a.desktop",
            "[Desktop Entry]\nType=Application\nName=System A\nExec=sa\n",
        );
        write(
            &system,
            "b.desktop",
            "[Desktop Entry]\nType=Application\nName=System B\nExec=sb\n",
        );
        let apps = scan_desktop_dirs(&[
            user.clone(),
            system.clone(),
            user.clone(),
            tmp.path().join("missing"),
        ]);
        let names: Vec<_> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["User A", "System B"]);
    }

    #[cfg(unix)]
    #[test]
    fn search_dirs_follow_xdg() {
        let dirs = desktop_search_dirs(
            Some("/home/u/.local/share".into()),
            Some("/opt/a:/opt/b".into()),
        );
        assert_eq!(dirs[0], Path::new("/home/u/.local/share/applications"));
        assert_eq!(dirs[1], Path::new("/opt/a/applications"));
        assert_eq!(dirs[2], Path::new("/opt/b/applications"));
        assert!(dirs.contains(&PathBuf::from("/usr/share/applications")));
        let defaults = desktop_search_dirs(None, None);
        assert_eq!(defaults[0], Path::new("/usr/local/share/applications"));
    }

    #[test]
    fn finds_shortcuts_recursively() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a.lnk", "");
        write(&tmp.path().join("Sub/Deeper"), "b.LNK", "");
        write(tmp.path(), "c.txt", "");
        let mut found = Vec::new();
        find_shortcuts(tmp.path(), &mut found);
        let names: Vec<_> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["b.LNK", "a.lnk"]);
    }
}
