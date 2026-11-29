//! Terminal frontend (Phase 3B): ratatui + crossterm, fzf-like layout, same
//! features as the egui frontend except background mode (a terminal can't
//! hide itself, so Escape, Hide and Quit all exit).
//!
//! The UI is drawn on the terminal device (`/dev/tty`) rather than stdout,
//! so stdout is free to carry a result: with `--emit` or `--print` the chosen
//! file is reported there instead of opened (see [`emit`]), which is how the
//! zle widget in `shell/khala.zsh` gets it into the command line.

mod emit;
mod git_lens;
mod input;
mod preview;
mod sources;
mod symbol_view;
mod view;

use emit::{OutputMode, Pick};
use input::{ListKey, PreviewScroll};
use khala_app::{App, AppMode, AppOptions, FrontendRequest, Input};
use khala_core::config::{Config, load_config};
use khala_core::keys::{Key, KeyCombo, Modifiers};
use preview::{Preview, Previewer, Target};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, MouseEventKind,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use ratatui::crossterm::{cursor, execute};
use ratatui::layout::Rect;
use sources::SourcePreviewer;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use view::{Layout, ViewOptions};

const USAGE: &str = "\
khala-tui: keyboard-driven file and app launcher for the terminal

Usage: khala-tui [--bottom] [--config PATH] [--root DIR]... [--dirs]
                 [--emit | --print]
       khala-tui --record DIR

  --bottom        prompt at the bottom, best match nearest it (like fzf);
                  by default it's at the top, best match first
  --config PATH   use this config file instead of the default
  --root DIR      index DIR instead of the configured roots (repeatable)
  --dirs          find only directories, the most visited first; with
                  --emit, Enter cds there (\"run\" + command)
  --record DIR    count a visit of DIR for the ranking and exit (for a
                  shell's chpwd hook: every cd makes it rank higher)
  --emit          report the chosen file on stdout for a shell widget:
                    Enter      insert its path   (\"insert\" + path)
                    Alt+Enter  cd to it/its dir  (\"run\" + command)
                    Ctrl+E     open in $EDITOR   (\"run\" + command)
  --print         print the chosen path on stdout instead of opening it
  -h, --help      show this help

Lists the files below the roots, then type to search them, `>` for utility
actions, `!` for applications, `#` for file contents, `:` for symbols
(needs universal-ctags), `;` for custom sources, `@` for the git lens
(experimental) of the repository the (only) root or the current
directory is in.
Enter runs, Tab/Right opens the actions of a file, Esc or Ctrl+C quits.
With --emit/--print the exit status is 0 if something was picked, else 130.";

struct Args {
    prompt_top: bool,
    config: Option<PathBuf>,
    roots: Vec<PathBuf>,
    output: OutputMode,
    dirs: bool,
    record: Option<PathBuf>,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Option<Args>, String> {
    let mut parsed = Args {
        prompt_top: true,
        config: None,
        roots: Vec::new(),
        output: OutputMode::Run,
        dirs: false,
        record: None,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bottom" => parsed.prompt_top = false,
            "--config" => {
                parsed.config = Some(args.next().ok_or("--config needs a path")?.into());
            }
            "--root" => parsed
                .roots
                .push(args.next().ok_or("--root needs a directory")?.into()),
            "--emit" | "--print" => {
                let mode = if arg == "--emit" {
                    OutputMode::Emit
                } else {
                    OutputMode::Print
                };
                if parsed.output != OutputMode::Run && parsed.output != mode {
                    return Err("--emit and --print exclude each other".into());
                }
                parsed.output = mode;
            }
            "--dirs" => parsed.dirs = true,
            "--record" => {
                parsed.record = Some(args.next().ok_or("--record needs a directory")?.into());
            }
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Some(parsed))
}

/// What the event loop reacts to: terminal events and results from the ranker
enum Msg {
    Terminal(Event),
    /// The app has new results (its `notify` callback fired)
    Wake,
    /// A preview is ready
    PreviewReady,
    /// Reading terminal events failed for good
    InputFailed,
}

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
static ENHANCED_KEYS: AtomicBool = AtomicBool::new(false);

type Tui = Terminal<CrosstermBackend<File>>;

/// The terminal itself, whatever stdin and stdout are redirected to
fn open_tty() -> io::Result<File> {
    #[cfg(unix)]
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty");
    #[cfg(windows)]
    let tty = std::fs::OpenOptions::new().write(true).open("CONOUT$");
    tty
}

fn setup_terminal(mut out: File) -> io::Result<Tui> {
    enable_raw_mode()?;
    TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
    execute!(
        out,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    // Lets terminals that can, report Ctrl+digit and friends distinctly
    if with_stdout_on_tty(&out, supports_keyboard_enhancement).unwrap_or(false)
        && execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .is_ok()
    {
        ENHANCED_KEYS.store(true, Ordering::SeqCst);
    }
    Terminal::new(CrosstermBackend::new(out))
}

/// Runs `f` with fd 1 pointing at the terminal, if stdout is redirected.
///
/// crossterm's keyboard-enhancement query opens `/dev/tty` read-only, so its
/// write fails and it falls back to stdout: under `$(khala-tui --emit)` the
/// query would land in the result, the terminal would never answer and the
/// first keys typed would be swallowed while crossterm waits for the reply.
#[cfg(unix)]
fn with_stdout_on_tty<R>(tty: &File, f: impl FnOnce() -> R) -> R {
    use std::os::fd::AsRawFd;
    if io::stdout().is_terminal() {
        return f();
    }
    let _ = io::stdout().flush();
    // SAFETY: plain fd calls; fd 1 is restored before returning and `saved`
    // is closed exactly once
    let saved = unsafe { libc::dup(libc::STDOUT_FILENO) };
    if saved < 0 || unsafe { libc::dup2(tty.as_raw_fd(), libc::STDOUT_FILENO) } < 0 {
        if saved >= 0 {
            unsafe { libc::close(saved) };
        }
        return f();
    }
    let result = f();
    let _ = io::stdout().flush();
    unsafe {
        libc::dup2(saved, libc::STDOUT_FILENO);
        libc::close(saved);
    }
    result
}

/// Windows queries the console directly, not through stdout
#[cfg(windows)]
fn with_stdout_on_tty<R>(_tty: &File, f: impl FnOnce() -> R) -> R {
    f()
}

/// Idempotent and best effort: also runs from the panic hook
fn restore_terminal() {
    if !TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    // A fresh handle: this also runs from the panic hook
    if let Ok(mut out) = open_tty() {
        if ENHANCED_KEYS.swap(false, Ordering::SeqCst) {
            let _ = execute!(out, PopKeyboardEnhancementFlags);
        }
        let _ = execute!(
            out,
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen,
            cursor::Show
        );
    }
    let _ = disable_raw_mode();
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

fn viewport_input(area: Rect, prompt_top: bool) -> Input {
    Input::Viewport {
        max_visible_items: Layout::new(area, prompt_top).list_rows().max(1),
    }
}

/// Replays deferred moves while the new results make room for them; drops
/// them once the real end of the results is reached
fn replay_deferred(app: &mut App, deferred: &mut Vec<Input>) {
    while let Some(input) = deferred.first().cloned() {
        match input::classify(input, app.state()) {
            // Moves never quit
            ListKey::Pass(input) => drop(app.handle(input)),
            ListKey::Defer(_) => return,
            ListKey::Ignore => {
                deferred.clear();
                return;
            }
        }
        deferred.remove(0);
    }
}

/// Lines the mouse wheel scrolls the preview by
const WHEEL_LINES: isize = 3;

/// Moves the preview's scroll position, keeping the last line at the bottom
fn scroll_preview(options: &mut ViewOptions, step: PreviewScroll, pane: Rect, preview: &Preview) {
    let page = view::preview_rows(pane).max(1) as isize;
    let delta = match step {
        PreviewScroll::Lines(n) => n,
        PreviewScroll::Pages(n) => n * page,
    };
    let max = view::max_preview_scroll(preview, pane);
    let current = options.preview_scroll.min(max);
    options.preview_scroll = current.saturating_add_signed(delta).min(max);
}

/// A terminal can't hide, so hiding is quitting too
fn is_exit(request: &FrontendRequest) -> bool {
    matches!(request, FrontendRequest::Quit | FrontendRequest::Hide)
}

/// Runs until the app asks to quit (or the input fails, or something is
/// picked in emit/print mode), then returns so the caller can restore the
/// terminal and shut the app down.
fn run(
    terminal: &mut Tui,
    app: &mut App,
    rx: &mpsc::Receiver<Msg>,
    previewer: &Previewer,
    source_previewer: &SourcePreviewer,
    prompt_top: bool,
    output: OutputMode,
) -> io::Result<Option<Pick>> {
    let mut options = ViewOptions {
        prompt_top,
        ctrl_digit_hints: ENHANCED_KEYS.load(Ordering::SeqCst),
        emit: output == OutputMode::Emit,
        preview: true,
        preview_scroll: 0,
        relative_paths: app.relative_paths(),
        file_details: false,
        help: false,
        help_scroll: 0,
        preview_hit: 0,
        group_matches: app.group_matches(),
    };
    // Which row the current match refers to: another row starts at its first
    let mut hit_row: Option<(Target, usize)> = None;
    let group_toggle = KeyCombo::new(Key::Letter('g'), Modifiers::CTRL);
    // What the scroll position refers to: a new selection starts at the top
    // (and a content match's line, which it opens at)
    let mut scrolled: Option<(Target, Option<u64>)> = None;
    // The git lens shows a change's file instead of its diff (Ctrl+D)
    let mut git_file = false;
    let git_file_toggle = KeyCombo::new(Key::Letter('d'), Modifiers::CTRL);
    let stage_toggle = KeyCombo::new(Key::Letter('s'), Modifiers::CTRL);
    let preview_toggle = KeyCombo::new(Key::Letter('p'), Modifiers::CTRL);
    let paths_toggle = KeyCombo::new(Key::Letter('r'), Modifiers::CTRL);
    let details_toggle = KeyCombo::new(Key::Letter('l'), Modifiers::CTRL);
    let kinds_toggle = KeyCombo::new(Key::Letter('t'), Modifiers::CTRL);
    let usages = KeyCombo::new(Key::Letter('u'), Modifiers::CTRL);
    // Removes the selected item from the frecency pick log
    let forget = KeyCombo::new(Key::Letter('x'), Modifiers::CTRL);
    let size = terminal.size()?;
    let mut area = Rect::new(0, 0, size.width, size.height);
    if app
        .handle(viewport_input(area, prompt_top))
        .iter()
        .any(is_exit)
    {
        return Ok(None);
    }

    // Moves past the loaded results, replayed as more arrive (input::ListKey)
    let mut deferred: Vec<Input> = Vec::new();
    loop {
        let target = options
            .preview
            .then(|| preview_target(app.state(), git_file))
            .flatten();
        if let Some(target) = &target {
            previewer.request(target);
        }
        // Custom source items without a path: their fields or preview_cmd
        let source_row = options
            .preview
            .then(|| sources::preview_row(app.state()))
            .flatten()
            .filter(|_| target.is_none())
            .cloned();
        if let Some(row) = &source_row {
            source_previewer.request(row);
        }
        let preview = match &source_row {
            Some(row) => source_previewer.get(row),
            None => target.as_ref().and_then(|target| previewer.get(target)),
        };
        // A source item is identified by its key, for the scroll state
        let target = target.or_else(|| {
            source_row
                .as_ref()
                .map(|row| Target::File(PathBuf::from(&row.key)))
        });
        let row = target.clone().map(|target| (target, app.state().selected));
        if row != hit_row {
            options.preview_hit = 0;
            hit_row = row;
        }
        let line = git_lens::preview_hits(app.state(), preview.as_deref())
            .get(options.preview_hit)
            .map(|hit| hit.line);
        let shown = target.clone().map(|target| (target, line));
        if shown != scrolled {
            // A match opens a third down the pane, the line marked
            let rows = options
                .layout(area, app.state())
                .preview()
                .map_or(0, view::preview_rows);
            let index = line.map(|l| usize::try_from(l.saturating_sub(1)).unwrap_or(usize::MAX));
            options.preview_scroll = index.map_or(0, |i| i.saturating_sub(rows / 3));
            scrolled = shown;
        }
        terminal.draw(|frame| view::render(frame, app, options, preview.as_deref()))?;

        // Block for one message, then take everything that's already queued
        // before drawing again
        let Ok(first) = rx.recv() else {
            return Ok(None);
        };
        let mut msg = Some(first);
        while let Some(m) = msg.take().or_else(|| rx.try_recv().ok()) {
            let inputs = match m {
                Msg::Wake => {
                    if app.poll_results() {
                        replay_deferred(app, &mut deferred);
                    }
                    continue;
                }
                Msg::PreviewReady => continue,
                Msg::InputFailed => return Ok(None),
                Msg::Terminal(Event::Key(key)) => {
                    if input::is_interrupt(&key) {
                        return Ok(None);
                    }
                    // The key overview: arrows and pages scroll it when it
                    // doesn't fit, any other key closes it and does nothing else
                    if key.kind != KeyEventKind::Release {
                        if options.help {
                            let max = view::help_max_scroll(area, options);
                            let page = usize::from(area.height / 2).max(1);
                            let scroll = options.help_scroll.min(max);
                            options.help_scroll = match key.code {
                                KeyCode::Up if max > 0 => scroll.saturating_sub(1),
                                KeyCode::Down if max > 0 => (scroll + 1).min(max),
                                KeyCode::PageUp if max > 0 => scroll.saturating_sub(page),
                                KeyCode::PageDown if max > 0 => (scroll + page).min(max),
                                _ => {
                                    options.help = false;
                                    0
                                }
                            };
                            continue;
                        }
                        if key.code == KeyCode::F(1) {
                            options.help = true;
                            options.help_scroll = 0;
                            continue;
                        }
                    }
                    // Alt+Up/Down: the previous/next match of a content search row
                    if key.modifiers == KeyModifiers::ALT
                        && matches!(key.code, KeyCode::Up | KeyCode::Down)
                        && key.kind != KeyEventKind::Release
                    {
                        let n = git_lens::preview_hits(app.state(), preview.as_deref()).len();
                        if n > 0 {
                            let step = if key.code == KeyCode::Down { 1 } else { n - 1 };
                            options.preview_hit = (options.preview_hit + step) % n;
                        }
                        continue;
                    }
                    if let Some(step) = input::preview_scroll(&key) {
                        let pane = options.layout(area, app.state()).preview();
                        if let (Some(pane), Some(preview)) = (pane, preview.as_deref()) {
                            scroll_preview(&mut options, step, pane, preview);
                            continue;
                        }
                    }
                    let Some(input) = input::translate_key(key) else {
                        continue;
                    };
                    if matches!(app.state().mode, AppMode::GitLens { .. }) {
                        if input == Input::Key(git_file_toggle) {
                            git_file = !git_file;
                            continue;
                        }
                        if input == Input::Key(stage_toggle) {
                            app.git_toggle_stage();
                            continue;
                        }
                    }
                    if input == Input::Key(preview_toggle) {
                        options.preview = !options.preview;
                        continue;
                    }
                    if input == Input::Key(group_toggle) {
                        app.set_group_matches(!app.group_matches());
                        options.group_matches = app.group_matches();
                        continue;
                    }
                    if input == Input::Key(kinds_toggle) && !app.state().dirs_only {
                        use khala_core::ranker::Kinds;
                        app.set_kinds(match app.state().kinds {
                            Kinds::All => Kinds::Files,
                            Kinds::Files => Kinds::Dirs,
                            Kinds::Dirs => Kinds::All,
                        });
                        continue;
                    }
                    if input == Input::Key(details_toggle) {
                        options.file_details = !options.file_details;
                        continue;
                    }
                    // Symbol search: the selected symbol's usages
                    if input == Input::Key(usages) && app.search_usages() {
                        continue;
                    }
                    if input == Input::Key(forget) {
                        app.forget_selected();
                        continue;
                    }
                    if input == Input::Key(paths_toggle) {
                        app.set_relative_paths(!app.relative_paths());
                        options.relative_paths = app.relative_paths();
                        continue;
                    }
                    match input::list_key(input, prompt_top, app.state()) {
                        ListKey::Pass(input) => {
                            deferred.clear();
                            vec![input]
                        }
                        ListKey::Ignore => continue,
                        ListKey::Defer(input) => {
                            deferred.push(input);
                            continue;
                        }
                    }
                }
                Msg::Terminal(Event::Mouse(mouse)) => {
                    let layout = options.layout(area, app.state());
                    // The wheel over the preview scrolls it
                    if let (Some(pane), Some(preview)) = (layout.preview(), preview.as_deref())
                        && pane.contains(ratatui::layout::Position::new(mouse.column, mouse.row))
                    {
                        let step = match mouse.kind {
                            MouseEventKind::ScrollUp => Some(-WHEEL_LINES),
                            MouseEventKind::ScrollDown => Some(WHEEL_LINES),
                            _ => None,
                        };
                        if let Some(lines) = step {
                            scroll_preview(
                                &mut options,
                                PreviewScroll::Lines(lines),
                                pane,
                                preview,
                            );
                        }
                        continue;
                    }
                    input::translate_mouse(mouse, &layout, app.state())
                        .into_iter()
                        .collect()
                }
                Msg::Terminal(Event::Paste(text)) => vec![Input::Text(text)],
                Msg::Terminal(Event::Resize(width, height)) => {
                    area = Rect::new(0, 0, width, height);
                    vec![viewport_input(area, prompt_top)]
                }
                Msg::Terminal(_) => continue,
            };
            for input in inputs {
                if output != OutputMode::Run
                    && let Some(pick) = emit::pick_for(&input, app.state())
                {
                    // Edit at the match shown, not the row's first
                    let pick = match pick {
                        // A change in the git lens: at the hunk shown
                        Pick::Edit(path, None)
                            if matches!(app.state().mode, AppMode::GitLens { .. }) =>
                        {
                            let line = git_lens::edit_line(preview.as_deref(), options.preview_hit);
                            Pick::Edit(path, line)
                        }
                        Pick::Edit(path, Some(_)) => {
                            let line = view::selected_hits(app.state())
                                .get(options.preview_hit)
                                .map(|hit| hit.line);
                            Pick::Edit(path, line)
                        }
                        pick => pick,
                    };
                    return Ok(Some(pick));
                }
                // A source action runs in this terminal, once it's restored
                if output == OutputMode::Run
                    && let Some(command) = emit::source_command_for(&input, app.state())
                {
                    return Ok(Some(Pick::Source(command)));
                }
                if app.handle(input).iter().any(is_exit) {
                    return Ok(None);
                }
            }
        }
    }
}

fn main() {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{USAGE}");
            return;
        }
        Err(e) => {
            eprintln!("khala-tui: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    if let Some(dir) = &args.record {
        std::process::exit(record_visit(dir, args.config.as_deref()));
    }
    let tty = match open_tty() {
        Ok(tty) if tty.is_terminal() => tty,
        _ => {
            eprintln!("khala-tui needs a terminal");
            std::process::exit(1);
        }
    };
    let index_roots = match resolve_roots(&args.roots) {
        Ok(roots) => roots,
        Err(e) => {
            eprintln!("khala-tui: {e}");
            std::process::exit(2);
        }
    };

    let loaded = load_config(&args.config.unwrap_or_else(Config::default_path));
    let (tx, rx) = mpsc::channel();
    let notify = {
        let tx = tx.clone();
        Arc::new(move || {
            let _ = tx.send(Msg::Wake);
        })
    };
    let mut app = App::new(
        loaded.config,
        AppOptions {
            background_mode_active: false,
            startup_errors: loaded.warnings,
            index_roots,
            // A shell picker starts out listing what's there, like fd | fzf
            empty_query_lists_all: true,
            dirs_only: args.dirs,
            relative_paths: true,
            group_matches: true,
            // The repository of the one root (the shell widget's $PWD),
            // else of the current directory
            git_dir: args
                .roots
                .first()
                .filter(|_| args.roots.len() == 1)
                .cloned(),
            ..AppOptions::default()
        },
        notify,
    );

    install_panic_hook();
    let mut terminal = match setup_terminal(tty) {
        Ok(terminal) => terminal,
        Err(e) => {
            restore_terminal();
            app.shutdown();
            eprintln!("khala-tui: cannot set up the terminal: {e}");
            std::process::exit(1);
        }
    };

    let previewer = {
        let tx = tx.clone();
        Previewer::new(move || {
            let _ = tx.send(Msg::PreviewReady);
        })
    };
    let source_previewer = {
        let tx = tx.clone();
        SourcePreviewer::new(move || {
            let _ = tx.send(Msg::PreviewReady);
        })
    };

    // The thread ends with the process: it can't be woken out of `read`
    std::thread::spawn(move || {
        while let Ok(event) = event::read() {
            if tx.send(Msg::Terminal(event)).is_err() {
                return;
            }
        }
        let _ = tx.send(Msg::InputFailed);
    });

    let result = run(
        &mut terminal,
        &mut app,
        &rx,
        &previewer,
        &source_previewer,
        args.prompt_top,
        args.output,
    );
    restore_terminal();
    drop(terminal);
    // A directory jumper's Enter goes there
    let result = match result {
        Ok(Some(Pick::Insert(path))) if args.dirs => Ok(Some(Pick::Cd(path))),
        other => other,
    };
    // The shell acts on the pick, so remember it here
    if let Ok(Some(pick)) = &result {
        if let Some(target) = pick.target() {
            app.record_path_pick(&target);
        } else if matches!(pick, Pick::Source(_))
            && let Some(key) = app.selected_key()
        {
            // A custom source's action, run here or by the shell
            app.record_pick(&key);
        }
    }
    app.shutdown();
    match result {
        Err(e) => {
            eprintln!("khala-tui: {e}");
            std::process::exit(1);
        }
        Ok(Some(Pick::Source(command))) if args.output == OutputMode::Run => {
            run_in_terminal(&command)
        }
        // Only now, with the terminal restored, so nothing mixes with drawing
        Ok(Some(pick)) => {
            let cwd = std::env::current_dir().ok();
            let editor = std::env::var("VISUAL")
                .or_else(|_| std::env::var("EDITOR"))
                .ok();
            let text = emit::render(&pick, args.output, cwd.as_deref(), editor.as_deref());
            let mut stdout = io::stdout().lock();
            if stdout
                .write_all(text.as_bytes())
                .and_then(|()| stdout.flush())
                .is_err()
            {
                std::process::exit(1);
            }
        }
        Ok(None) if args.output != OutputMode::Run => std::process::exit(130),
        Ok(None) => {}
    }
}

/// What the preview shows: in the git lens, a diff, commit or branch log;
/// elsewhere the selected path
fn preview_target(state: &khala_app::State, git_file: bool) -> Option<Target> {
    if matches!(state.mode, AppMode::GitLens { .. }) {
        return git_lens::preview_target(state, git_file);
    }
    view::preview_target(state).map(Target::from)
}

/// Runs a custom source's action in this terminal (`ssh host` wants it) and
/// exits with its status
fn run_in_terminal(command: &khala_core::sources::SourceCommand) -> ! {
    match command.command().status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(e) => {
            eprintln!("khala-tui: {}: {e}", command.shell_cmd);
            std::process::exit(1);
        }
    }
}

/// `--root` directories as absolute paths, so results are absolute too.
/// `None` without any: index the configured roots.
fn resolve_roots(roots: &[PathBuf]) -> Result<Option<BTreeSet<PathBuf>>, String> {
    if roots.is_empty() {
        return Ok(None);
    }
    roots
        .iter()
        .map(|root| match std::fs::canonicalize(root) {
            Ok(path) if path.is_dir() => Ok(path),
            Ok(_) => Err(format!("--root {}: not a directory", root.display())),
            Err(e) => Err(format!("--root {}: {e}", root.display())),
        })
        .collect::<Result<_, _>>()
        .map(Some)
}

/// `--record DIR`: counts a visit of DIR in the pick log, as if it had been
/// picked, unless frecency is off in the config. Quiet on purpose: it runs
/// on every `cd`. Returns the exit status.
fn record_visit(dir: &std::path::Path, config: Option<&std::path::Path>) -> i32 {
    let config_path = config.map_or_else(Config::default_path, std::path::Path::to_path_buf);
    // Not load_config: that writes a default config, which a hook shouldn't
    if config_path.exists() && !load_config(&config_path).config.frecency {
        return 0;
    }
    let Ok(dir) = std::fs::canonicalize(dir) else {
        return 1;
    };
    let Some(key) = khala_core::frecency::file_key(&dir) else {
        return 1;
    };
    let path = khala_core::frecency::default_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match khala_core::frecency::record_in_file(&path, &key, khala_core::frecency::now()).1 {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Option<Args>, String> {
        parse_args(list.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn argument_parsing() {
        let a = args(&[]).unwrap().unwrap();
        assert!(a.prompt_top && a.config.is_none() && a.roots.is_empty());
        assert_eq!(a.output, OutputMode::Run);
        let a = args(&["--emit", "--root", "a", "--root", "b"])
            .unwrap()
            .unwrap();
        assert_eq!(a.output, OutputMode::Emit);
        assert_eq!(a.roots, [PathBuf::from("a"), PathBuf::from("b")]);
        assert_eq!(
            args(&["--print"]).unwrap().unwrap().output,
            OutputMode::Print
        );
        assert!(args(&["--emit", "--print"]).is_err());
        assert!(args(&["--root"]).is_err());
        let a = args(&["--bottom", "--config", "x.ini"]).unwrap().unwrap();
        assert!(!a.prompt_top);
        assert_eq!(a.config, Some(PathBuf::from("x.ini")));
        assert!(args(&["--help"]).unwrap().is_none());
        assert!(args(&["--config"]).is_err());
        assert!(args(&["--nope"]).is_err());
        let a = args(&["--emit", "--dirs"]).unwrap().unwrap();
        assert!(a.dirs && a.record.is_none());
        let a = args(&["--record", "/tmp"]).unwrap().unwrap();
        assert_eq!(a.record, Some(PathBuf::from("/tmp")));
        assert!(args(&["--record"]).is_err());
    }

    #[test]
    fn roots_are_made_absolute_and_must_be_directories() {
        assert_eq!(resolve_roots(&[]), Ok(None));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "").unwrap();
        let roots = resolve_roots(&[dir.path().join(".")]).unwrap().unwrap();
        assert_eq!(roots, [dir.path().canonicalize().unwrap()].into());
        assert!(
            resolve_roots(&[file])
                .unwrap_err()
                .contains("not a directory")
        );
        assert!(resolve_roots(&[dir.path().join("missing")]).is_err());
    }

    #[test]
    fn viewport_excludes_prompt_and_hints() {
        assert_eq!(
            viewport_input(Rect::new(0, 0, 80, 24), false),
            Input::Viewport {
                max_visible_items: 22
            }
        );
        assert_eq!(
            viewport_input(Rect::new(0, 0, 80, 1), true),
            Input::Viewport {
                max_visible_items: 1
            }
        );
    }
}
