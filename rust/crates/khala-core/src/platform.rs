//! Platform helpers: paths, clipboard, launching things, autostart.
//!
//! Ports the `platform` namespace from `src/utility_linux.cpp` and
//! `src/utility_win32.cpp`.
//!
//! Clipboard: on X11 and Wayland the clipboard content is owned by the
//! process that set it and disappears when that process exits. Khala often
//! quits right after copying (`quit_on_action`), so copying must survive
//! that, as it does in the C++.
//!
//! How the C++ does it: it pipes the text into `xclip -selection clipboard`
//! and waits for it; xclip forks into the background and keeps serving the
//! selection after khala is gone. The Rust port keeps that design (a helper
//! process instead of a dependency such as `arboard`, whose Linux backend has
//! to keep the owning process alive), and picks the helper by session:
//! `wl-copy` on Wayland (khala runs as a native Wayland client there, and
//! xclip would only reach XWayland), then `xclip`, then `xsel`. On Windows the
//! clipboard is owned by the OS, so it is set directly.
//!
//! Deviations from the C++:
//! - `open_file`/`open_directory` honour the configured `editor` and
//!   `file_manager` (the C++ always used `xdg-open` / the shell default).
//!   Empty or `xdg-open` mean the system default on both platforms.
//! - Linux autostart is implemented (declared but missing in the C++).
//! - Windows clipboard text is `CF_UNICODETEXT` (the C++ used `CF_TEXT`, which
//!   mangles non-ASCII); the autostart registry value is quoted.
//! - Custom command environment variables are set on the child only (the
//!   Windows C++ modified and restored its own environment).
//! - A command that cannot be started is reported; the C++ double fork hid
//!   exec failures.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const APP_NAME: &str = "khala";

/// The bytes the index stores for a path: `OsStr::as_encoded_bytes`, i.e.
/// raw bytes on Unix and WTF-8 on Windows.
pub fn path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

/// Inverse of [`path_bytes`]. Only valid for bytes that came from
/// `path_bytes` in this process (true for everything in the index).
pub fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    // SAFETY: the bytes were produced by `as_encoded_bytes` on this platform
    // in this process, which is the requirement of `from_encoded_bytes_unchecked`.
    PathBuf::from(unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(bytes) })
}

/// For display: lossy UTF-8
pub fn display_path(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `HOME` (Unix) / `USERPROFILE` (Windows), if it names a directory
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    existing_dir(std::env::var_os(var)?)
}

fn existing_dir(p: impl Into<PathBuf>) -> Option<PathBuf> {
    let p = p.into();
    p.is_dir().then_some(p)
}

pub fn temp_dir() -> PathBuf {
    std::env::temp_dir()
}

/// `~/.local/share/khala` on Linux, `%APPDATA%\khala` on Windows
pub fn user_data_dir() -> PathBuf {
    let var = if cfg!(windows) {
        "APPDATA"
    } else {
        "XDG_DATA_HOME"
    };
    user_data_dir_from(std::env::var_os(var), home_dir())
}

fn user_data_dir_from(base_env: Option<OsString>, home: Option<PathBuf>) -> PathBuf {
    let base = base_env
        .and_then(existing_dir)
        .or_else(|| {
            home.map(|h| {
                if cfg!(windows) {
                    h
                } else {
                    h.join(".local/share")
                }
            })
        })
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(APP_NAME)
}

/// Installed data (themes, commands), e.g. `/usr/local/share/khala`.
///
/// The C++ bakes `KHALA_INSTALL_DIR` in at build time. Here, in order:
/// 1. `KHALA_DATA_DIR` environment variable (development, tests)
/// 2. `<exe dir>/../share/khala`, so a relocated prefix keeps working
/// 3. `<exe dir>` if it contains `themes/` (Windows zip, portable layout)
/// 4. `KHALA_INSTALL_DIR` captured at compile time (`option_env!`)
/// 5. `/usr/local/share/khala` (Linux) or the exe dir (Windows)
pub fn khala_data_dir() -> PathBuf {
    let exe = std::env::current_exe().ok();
    resolve_data_dir(
        std::env::var_os("KHALA_DATA_DIR").map(PathBuf::from),
        exe.as_deref(),
        option_env!("KHALA_INSTALL_DIR"),
    )
}

fn resolve_data_dir(
    env: Option<PathBuf>,
    exe: Option<&Path>,
    compile_time: Option<&str>,
) -> PathBuf {
    if let Some(dir) = env.filter(|d| d.is_dir()) {
        return dir;
    }
    let exe_dir = exe.and_then(Path::parent);
    if let Some(dir) = exe_dir {
        let prefix = dir.join("../share").join(APP_NAME);
        if prefix.is_dir() {
            return prefix;
        }
        if dir.join("themes").is_dir() {
            return dir.to_path_buf();
        }
    }
    if let Some(dir) = compile_time.map(PathBuf::from).filter(|d| d.is_dir()) {
        return dir;
    }
    match (cfg!(windows), exe_dir) {
        (true, Some(dir)) => dir.to_path_buf(),
        _ => PathBuf::from("/usr/local/share").join(APP_NAME),
    }
}

/// `history.txt` in the user data dir, same as the C++
pub fn history_path() -> PathBuf {
    user_data_dir().join("history.txt")
}

/// Must keep working after the process exits (see module docs).
pub fn copy_to_clipboard(content: &str) -> Result<(), String> {
    sys::copy_to_clipboard(content)
}

/// Runs `args[0]` with the remaining arguments, detached: it survives khala
/// exiting, has no stdio, and is reaped so it never becomes a zombie.
pub fn run_command(args: &[String]) -> Result<(), String> {
    let (program, rest) = args.split_first().ok_or("No command specified")?;
    let mut command = Command::new(program);
    command.args(rest);
    sys::spawn_detached(command).map_err(|e| format!("Failed to launch command: {program}: {e}"))
}

/// Spawns `command` detached, like [`run_command`]: no stdio, survives
/// khala exiting, never a zombie
pub fn spawn_detached(command: Command) -> std::io::Result<()> {
    sys::spawn_detached(command)
}

/// Environment variables a custom command sees for its target. `EXTENSION`
/// includes the leading dot (`.txt`, like C++ `path::extension()`), and is
/// empty for files without one.
pub fn custom_command_env(path: &Path) -> Vec<(&'static str, OsString)> {
    let os = |p: Option<&OsStr>| p.map(OsStr::to_os_string).unwrap_or_default();
    let mut extension = OsString::new();
    if let Some(ext) = path.extension() {
        extension.push(".");
        extension.push(ext);
    }
    vec![
        ("FILEPATH", path.as_os_str().to_os_string()),
        ("FILENAME", os(path.file_name())),
        ("PARENT_DIR", os(path.parent().map(Path::as_os_str))),
        ("EXTENSION", extension),
    ]
}

/// Argument that makes `shell` run a command string. The Windows C++ logic,
/// kept for all platforms so it is testable: cmd -> `/c`, PowerShell ->
/// `-Command`, anything else -> `-c`.
pub fn shell_flag(shell: &str) -> &'static str {
    let lower = shell.to_lowercase();
    if lower.contains("cmd.exe") || lower.ends_with("cmd") {
        "/c"
    } else if lower.contains("powershell") || lower.contains("pwsh") {
        "-Command"
    } else {
        "-c"
    }
}

/// The (not yet spawned) command that runs `cmd` in `shell`, with the
/// environment variables for `path`.
pub fn build_custom_command(cmd: &str, path: Option<&Path>, shell: &str) -> Command {
    let mut command = Command::new(shell);
    command.arg(shell_flag(shell));
    sys::push_shell_command(&mut command, cmd);
    if let Some(path) = path {
        command.envs(custom_command_env(path));
    }
    command
}

/// Runs `cmd` with `shell`, setting `FILEPATH`, `FILENAME`, `PARENT_DIR` and
/// `EXTENSION` when `path` is given. With `stdout_to_clipboard`, waits for it
/// and copies its stdout.
pub fn run_custom_command(
    cmd: &str,
    path: Option<&Path>,
    stdout_to_clipboard: bool,
    shell: &str,
) -> Result<(), String> {
    if cmd.is_empty() {
        return Err("Custom command is empty".into());
    }
    let mut command = build_custom_command(cmd, path, shell);
    if !stdout_to_clipboard {
        return sys::spawn_detached(command)
            .map_err(|e| format!("Custom command failed: {cmd}: {e}"));
    }
    let output = sys::capture_stdout(&mut command)
        .map_err(|e| format!("Custom command failed: {cmd}: {e}"))?;
    if !output.status.success() {
        return Err(format!("Custom command failed: {cmd}"));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let text = trim_output(&text);
    if !text.is_empty() {
        copy_to_clipboard(text)?;
    }
    Ok(())
}

/// Drops one trailing newline (`\r\n` on Windows), like the C++
fn trim_output(output: &str) -> &str {
    let Some(rest) = output.strip_suffix('\n') else {
        return output;
    };
    if cfg!(windows) {
        rest.strip_suffix('\r').unwrap_or(rest)
    } else {
        rest
    }
}

/// `editor`/`file_manager` setting to a command line (whitespace separated).
/// `None` means "system default" and is handled by `sys::shell_open`.
fn custom_opener(setting: &str) -> Option<Vec<String>> {
    let parts: Vec<String> = setting.split_whitespace().map(String::from).collect();
    let is_default = parts.is_empty() || parts == ["xdg-open"];
    if is_default {
        return if cfg!(windows) {
            None
        } else {
            Some(vec!["xdg-open".into()])
        };
    }
    Some(parts)
}

fn open_with(setting: &str, path: &Path, directory: bool) -> Result<(), String> {
    match custom_opener(setting) {
        Some(mut args) => {
            args.push(path.to_string_lossy().into_owned());
            run_command(&args)
        }
        None => sys::shell_open(path, directory),
    }
}

pub fn open_file(path: &Path, editor: &str) -> Result<(), String> {
    open_with(editor, path, false)
}

pub fn open_directory(path: &Path, file_manager: &str) -> Result<(), String> {
    open_with(file_manager, path, true)
}

/// Registers or removes khala from login autostart. Linux:
/// `~/.config/autostart/khala.desktop`; Windows: the `Run` registry key.
pub fn setup_autostart(enable: bool) -> Result<(), String> {
    sys::setup_autostart(enable)
}

pub fn is_autostart_enabled() -> bool {
    sys::is_autostart_enabled()
}

/// `$XDG_CONFIG_HOME/autostart/khala.desktop`
pub fn autostart_file_path() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .and_then(existing_dir)
        .or_else(|| home_dir().map(|h| h.join(".config")))?;
    Some(config.join("autostart").join("khala.desktop"))
}

/// Contents of the autostart `.desktop` file for `exe`
pub fn autostart_entry(exe: &Path) -> String {
    // Exec: quote and escape per the desktop entry spec
    let mut quoted = String::from("\"");
    for c in exe.to_string_lossy().chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    format!(
        "[Desktop Entry]\nType=Application\nName=Khala\n\
         Comment=Application launcher and file finder\n\
         Exec={quoted}\nX-GNOME-Autostart-enabled=true\n"
    )
}

/// Writes (`enable`) or removes the autostart file at `file`
pub fn setup_autostart_file(file: &Path, exe: &Path, enable: bool) -> Result<(), String> {
    if enable {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(file, autostart_entry(exe)).map_err(|e| format!("{}: {e}", file.display()))
    } else {
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("{}: {e}", file.display()))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(unix)]
mod sys {
    use super::*;
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::Output;

    pub fn push_shell_command(command: &mut Command, cmd: &str) {
        command.arg(cmd);
    }

    /// New session (survives the terminal/parent going away), no stdio, and a
    /// thread that reaps the child so it never lingers as a zombie while khala
    /// keeps running. The thread disappears with khala; the child lives on.
    pub fn spawn_detached(mut command: Command) -> std::io::Result<()> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: setsid is async-signal-safe and touches no shared state.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    pub fn capture_stdout(command: &mut Command) -> std::io::Result<Output> {
        command.stdin(Stdio::null()).stderr(Stdio::inherit());
        command.output()
    }

    /// Helper commands that set the clipboard from stdin and keep serving it
    /// in the background after we exit
    pub fn clipboard_helpers(wayland: bool) -> Vec<&'static [&'static str]> {
        let mut helpers: Vec<&'static [&'static str]> = Vec::new();
        if wayland {
            helpers.push(&["wl-copy"]);
        }
        helpers.push(&["xclip", "-selection", "clipboard"]);
        helpers.push(&["xsel", "--clipboard", "--input"]);
        helpers
    }

    pub fn copy_to_clipboard(content: &str) -> Result<(), String> {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        for helper in clipboard_helpers(wayland) {
            let mut command = Command::new(helper[0]);
            command
                .args(&helper[1..])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("Failed to run {}: {e}", helper[0])),
            };
            let write = child
                .stdin
                .take()
                .map(|mut stdin| stdin.write_all(content.as_bytes()));
            // stdin is closed now; the helper daemonizes and exits 0
            let status = child.wait().map_err(|e| format!("{}: {e}", helper[0]))?;
            if let Some(Err(e)) = write {
                return Err(format!("Failed to write to clipboard helper: {e}"));
            }
            if !status.success() {
                return Err(format!(
                    "{} failed - clipboard may not be available",
                    helper[0]
                ));
            }
            return Ok(());
        }
        Err("No clipboard tool found: install wl-clipboard (Wayland) or xclip (X11)".into())
    }

    pub fn shell_open(path: &Path, _directory: bool) -> Result<(), String> {
        run_command(&["xdg-open".to_string(), path.to_string_lossy().into_owned()])
    }

    pub fn setup_autostart(enable: bool) -> Result<(), String> {
        let file = autostart_file_path().ok_or("Cannot determine autostart directory")?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        setup_autostart_file(&file, &exe, enable)
    }

    pub fn is_autostart_enabled() -> bool {
        autostart_file_path().is_some_and(|f| f.is_file())
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::process::Output;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SAM_FLAGS, REG_SZ,
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CF_UNICODETEXT: u32 = 13;
    const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    const RUN_VALUE: PCWSTR = w!("Khala");

    pub fn push_shell_command(command: &mut Command, cmd: &str) {
        // cmd.exe parses its own command line; std's quoting would break it
        command.raw_arg(cmd);
    }

    pub fn spawn_detached(mut command: Command) -> std::io::Result<()> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS);
        // Dropping the child closes its handles; the process keeps running
        command.spawn().map(drop)
    }

    pub fn capture_stdout(command: &mut Command) -> std::io::Result<Output> {
        command
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        command.output()
    }

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    pub fn copy_to_clipboard(content: &str) -> Result<(), String> {
        let units: Vec<u16> = content.encode_utf16().chain(Some(0)).collect();
        let bytes = units.len() * 2;
        // SAFETY: plain Win32 calls; the global block is sized for `units`,
        // and ownership passes to the clipboard on successful SetClipboardData.
        unsafe {
            OpenClipboard(None).map_err(|e| format!("Failed to open clipboard: {e}"))?;
            let result = (|| {
                EmptyClipboard().map_err(|e| format!("Failed to empty clipboard: {e}"))?;
                let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes)
                    .map_err(|e| format!("Failed to allocate clipboard memory: {e}"))?;
                let ptr = GlobalLock(hmem) as *mut u16;
                if ptr.is_null() {
                    let _ = GlobalFree(Some(hmem));
                    return Err("Failed to lock clipboard memory".to_string());
                }
                std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
                let _ = GlobalUnlock(hmem);
                if let Err(e) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0))) {
                    let _ = GlobalFree(Some(hmem));
                    return Err(format!("Failed to set clipboard data: {e}"));
                }
                Ok(())
            })();
            let _ = CloseClipboard();
            result
        }
    }

    pub fn shell_open(path: &Path, directory: bool) -> Result<(), String> {
        let verb = if directory { w!("explore") } else { w!("open") };
        let file = wide(path.as_os_str());
        // SAFETY: both strings are NUL-terminated and outlive the call.
        let result =
            unsafe { ShellExecuteW(None, verb, PCWSTR(file.as_ptr()), None, None, SW_SHOWNORMAL) };
        if result.0 as isize <= 32 {
            let what = if directory { "directory" } else { "file" };
            return Err(format!("Failed to open {what}: {}", path.display()));
        }
        Ok(())
    }

    fn open_run_key(access: REG_SAM_FLAGS) -> Option<HKEY> {
        let mut key = HKEY::default();
        // SAFETY: `key` is a valid out pointer.
        let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, access, &mut key) };
        status.is_ok().then_some(key)
    }

    pub fn setup_autostart(enable: bool) -> Result<(), String> {
        let key = open_run_key(KEY_SET_VALUE | KEY_QUERY_VALUE)
            .ok_or("Failed to open the Run registry key")?;
        let status = if enable {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut quoted = OsString::from("\"");
            quoted.push(exe);
            quoted.push("\"");
            let data = wide(&quoted);
            // SAFETY: reinterpreting u16 data as bytes of twice the length
            let bytes =
                unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), data.len() * 2) };
            // SAFETY: `key` is open; the buffer is valid for the call.
            unsafe { RegSetValueExW(key, RUN_VALUE, None, REG_SZ, Some(bytes)) }
        } else {
            // SAFETY: `key` is open.
            let status = unsafe { RegDeleteValueW(key, RUN_VALUE) };
            // already absent counts as success
            if status == ERROR_FILE_NOT_FOUND {
                ERROR_SUCCESS
            } else {
                status
            }
        };
        // SAFETY: `key` was opened above.
        let _ = unsafe { RegCloseKey(key) };
        status
            .ok()
            .map_err(|e| format!("Failed to update autostart: {e}"))
    }

    pub fn is_autostart_enabled() -> bool {
        let Some(key) = open_run_key(KEY_QUERY_VALUE) else {
            return false;
        };
        // SAFETY: `key` is open; all optional out pointers are null.
        let status = unsafe { RegQueryValueExW(key, RUN_VALUE, None, None, None, None) };
        // SAFETY: `key` was opened above.
        let _ = unsafe { RegCloseKey(key) };
        status.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_data_dir_prefers_existing_base() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = user_data_dir_from(Some(tmp.path().into()), Some("/home/x".into()));
        assert_eq!(dir, tmp.path().join("khala"));
        // nonexistent base falls back to home
        let dir = user_data_dir_from(Some("/definitely/not/here".into()), Some(tmp.path().into()));
        let expected = if cfg!(windows) {
            tmp.path().join("khala")
        } else {
            tmp.path().join(".local/share/khala")
        };
        assert_eq!(dir, expected);
        assert_eq!(user_data_dir_from(None, None), Path::new(".").join("khala"));
    }

    #[test]
    fn data_dir_resolution_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("prefix/bin")).unwrap();
        let exe = root.join("prefix/bin/khala");
        // nothing next to the exe: compile-time dir
        let ct = root.join("compiled");
        std::fs::create_dir(&ct).unwrap();
        assert_eq!(resolve_data_dir(None, Some(&exe), ct.to_str()), ct);
        // exe dir with themes
        std::fs::create_dir(root.join("prefix/bin/themes")).unwrap();
        assert_eq!(
            resolve_data_dir(None, Some(&exe), ct.to_str()),
            root.join("prefix/bin")
        );
        // prefix layout wins over that
        std::fs::create_dir_all(root.join("prefix/share/khala")).unwrap();
        let got = resolve_data_dir(None, Some(&exe), ct.to_str());
        assert_eq!(
            got.canonicalize().unwrap(),
            root.join("prefix/share/khala").canonicalize().unwrap()
        );
        // env override wins over everything
        let over = root.join("over");
        std::fs::create_dir(&over).unwrap();
        assert_eq!(
            resolve_data_dir(Some(over.clone()), Some(&exe), ct.to_str()),
            over
        );
    }

    #[test]
    fn history_lives_in_user_data_dir() {
        assert_eq!(history_path(), user_data_dir().join("history.txt"));
    }

    #[test]
    fn env_vars_for_path() {
        let env: Vec<_> = custom_command_env(Path::new("/a/b/report.final.txt"))
            .into_iter()
            .map(|(k, v)| (k, v.to_string_lossy().into_owned()))
            .collect();
        assert_eq!(
            env,
            vec![
                ("FILEPATH", "/a/b/report.final.txt".to_string()),
                ("FILENAME", "report.final.txt".to_string()),
                ("PARENT_DIR", "/a/b".to_string()),
                ("EXTENSION", ".txt".to_string()),
            ]
        );
        let env = custom_command_env(Path::new("/a/Makefile"));
        assert_eq!(env[3].1, "");
        // dotfiles have no extension, like C++ path::extension()
        assert_eq!(custom_command_env(Path::new("/a/.bashrc"))[3].1, "");
    }

    #[test]
    fn shell_flags() {
        assert_eq!(shell_flag("cmd.exe"), "/c");
        assert_eq!(shell_flag("C:\\Windows\\System32\\CMD.EXE"), "/c");
        assert_eq!(shell_flag("cmd"), "/c");
        assert_eq!(shell_flag("powershell"), "-Command");
        assert_eq!(shell_flag("pwsh.exe"), "-Command");
        assert_eq!(shell_flag("sh"), "-c");
        assert_eq!(shell_flag("/bin/bash"), "-c");
    }

    #[test]
    fn trims_one_newline() {
        assert_eq!(trim_output("abc\n"), "abc");
        assert_eq!(trim_output("abc\n\n"), "abc\n");
        assert_eq!(trim_output("abc"), "abc");
        assert_eq!(trim_output("\n"), "");
    }

    #[test]
    fn opener_settings() {
        assert_eq!(
            custom_opener("code -r"),
            Some(vec!["code".into(), "-r".into()])
        );
        if cfg!(windows) {
            assert_eq!(custom_opener(""), None);
            assert_eq!(custom_opener("xdg-open"), None);
        } else {
            assert_eq!(custom_opener(""), Some(vec!["xdg-open".into()]));
        }
    }

    #[test]
    fn empty_commands_are_errors() {
        assert!(run_command(&[]).is_err());
        assert!(run_custom_command("", None, false, "sh").is_err());
    }

    #[test]
    fn autostart_file_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("autostart/khala.desktop");
        let exe = Path::new("/opt/my apps/khala");
        setup_autostart_file(&file, exe, true).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("Exec=\"/opt/my apps/khala\"\n"));
        assert!(text.starts_with("[Desktop Entry]\nType=Application\n"));
        setup_autostart_file(&file, exe, false).unwrap();
        assert!(!file.exists());
        // removing twice is fine
        setup_autostart_file(&file, exe, false).unwrap();
    }

    #[cfg(unix)]
    mod unix {
        use super::*;

        #[test]
        fn clipboard_helper_order() {
            let wl = sys::clipboard_helpers(true);
            assert_eq!(wl[0], &["wl-copy"]);
            assert_eq!(wl[1][0], "xclip");
            let x11 = sys::clipboard_helpers(false);
            assert_eq!(x11[0][0], "xclip");
            assert_eq!(x11.last().unwrap()[0], "xsel");
        }

        #[test]
        fn custom_command_sees_env_vars() {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("my file.tar.gz");
            std::fs::write(&file, "x").unwrap();
            let mut command = build_custom_command(
                r#"printf '%s|%s|%s|%s' "$FILEPATH" "$FILENAME" "$PARENT_DIR" "$EXTENSION""#,
                Some(&file),
                "sh",
            );
            let out = sys::capture_stdout(&mut command).unwrap();
            assert!(out.status.success());
            assert_eq!(
                String::from_utf8(out.stdout).unwrap(),
                format!(
                    "{}|my file.tar.gz|{}|.gz",
                    file.display(),
                    tmp.path().display()
                )
            );
        }

        #[test]
        fn custom_command_without_path_sets_no_vars() {
            let mut command =
                build_custom_command(r#"printf '%s' "${FILEPATH-unset}""#, None, "sh");
            command.env_remove("FILEPATH");
            let out = sys::capture_stdout(&mut command).unwrap();
            assert_eq!(out.stdout, b"unset");
        }

        #[test]
        fn failing_capture_reports_error() {
            let err = run_custom_command("exit 3", None, true, "sh").unwrap_err();
            assert!(err.contains("Custom command failed: exit 3"));
        }

        #[test]
        fn detached_command_runs() {
            let tmp = tempfile::tempdir().unwrap();
            let marker = tmp.path().join("marker");
            let cmd = format!("touch '{}'", marker.display());
            run_custom_command(&cmd, None, false, "sh").unwrap();
            for _ in 0..100 {
                if marker.exists() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            panic!("detached command did not run");
        }

        #[test]
        fn missing_program_is_reported() {
            let err = run_command(&["/definitely/not/a/program".to_string()]).unwrap_err();
            assert!(err.starts_with("Failed to launch command"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn cmd_exe_sees_env_vars() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("my file.txt");
        let mut command = build_custom_command(
            "echo %FILENAME%,%PARENT_DIR%,%EXTENSION%",
            Some(&file),
            "cmd.exe",
        );
        let out = sys::capture_stdout(&mut command).unwrap();
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            text.trim_end(),
            format!("my file.txt,{},.txt", tmp.path().display())
        );
    }
}
