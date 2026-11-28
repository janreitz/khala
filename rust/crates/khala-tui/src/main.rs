//! Terminal frontend (Phase 3B): ratatui + crossterm, fzf-like layout, same
//! features as the egui frontend except background mode (a terminal can't
//! hide itself, so Escape, Hide and Quit all exit).

mod input;
mod view;

use khala_app::{App, AppOptions, FrontendRequest, Input};
use khala_core::config::{Config, load_config};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use ratatui::crossterm::{cursor, execute};
use ratatui::layout::Rect;
use std::io::{self, IsTerminal, Stdout};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use view::{Layout, ViewOptions};

const USAGE: &str = "\
khala-tui: keyboard-driven file and app launcher for the terminal

Usage: khala-tui [--reverse] [--config PATH]

  --reverse       prompt at the top, best match first (like fzf --reverse)
  --config PATH   use this config file instead of the default
  -h, --help      show this help

Type to search files, `>` for utility actions, `!` for applications.
Enter runs, Tab/Right opens the actions of a file, Esc or Ctrl+C quits.";

struct Args {
    reverse: bool,
    config: Option<PathBuf>,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Option<Args>, String> {
    let mut parsed = Args {
        reverse: false,
        config: None,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--reverse" => parsed.reverse = true,
            "--config" => {
                parsed.config = Some(args.next().ok_or("--config needs a path")?.into());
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
    /// Reading terminal events failed for good
    InputFailed,
}

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
static ENHANCED_KEYS: AtomicBool = AtomicBool::new(false);

fn setup_terminal() -> io::Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
    let mut out = io::stdout();
    execute!(
        out,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    // Lets terminals that can, report Ctrl+digit and friends distinctly
    if supports_keyboard_enhancement().unwrap_or(false)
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

/// Idempotent and best effort: also runs from the panic hook
fn restore_terminal() {
    if !TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let mut out = io::stdout();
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
    let _ = disable_raw_mode();
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

fn viewport_input(area: Rect, reverse: bool) -> Input {
    Input::Viewport {
        max_visible_items: Layout::new(area, reverse).list_rows().max(1),
    }
}

/// A terminal can't hide, so hiding is quitting too
fn is_exit(request: &FrontendRequest) -> bool {
    matches!(request, FrontendRequest::Quit | FrontendRequest::Hide)
}

/// Runs until the app asks to quit (or the input fails), then returns so the
/// caller can restore the terminal and shut the app down.
fn run(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    rx: &mpsc::Receiver<Msg>,
    reverse: bool,
) -> io::Result<()> {
    let options = ViewOptions {
        reverse,
        ctrl_digit_hints: ENHANCED_KEYS.load(Ordering::SeqCst),
    };
    let size = terminal.size()?;
    let mut area = Rect::new(0, 0, size.width, size.height);
    if app
        .handle(viewport_input(area, reverse))
        .iter()
        .any(is_exit)
    {
        return Ok(());
    }

    loop {
        terminal.draw(|frame| view::render(frame, app, options))?;

        // Block for one message, then take everything that's already queued
        // before drawing again
        let Ok(first) = rx.recv() else {
            return Ok(());
        };
        let mut msg = Some(first);
        while let Some(m) = msg.take().or_else(|| rx.try_recv().ok()) {
            let inputs = match m {
                Msg::Wake => {
                    app.poll_results();
                    continue;
                }
                Msg::InputFailed => return Ok(()),
                Msg::Terminal(Event::Key(key)) => {
                    if input::is_interrupt(&key) {
                        return Ok(());
                    }
                    input::translate_key(key).into_iter().collect()
                }
                Msg::Terminal(Event::Mouse(mouse)) => {
                    let layout = Layout::new(area, reverse);
                    input::translate_mouse(mouse, &layout, app.state())
                        .into_iter()
                        .collect()
                }
                Msg::Terminal(Event::Paste(text)) => vec![Input::Text(text)],
                Msg::Terminal(Event::Resize(width, height)) => {
                    area = Rect::new(0, 0, width, height);
                    vec![viewport_input(area, reverse)]
                }
                Msg::Terminal(_) => continue,
            };
            for input in inputs {
                if app.handle(input).iter().any(is_exit) {
                    return Ok(());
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
    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        eprintln!("khala-tui needs a terminal");
        std::process::exit(1);
    }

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
            ..AppOptions::default()
        },
        notify,
    );

    install_panic_hook();
    let mut terminal = match setup_terminal() {
        Ok(terminal) => terminal,
        Err(e) => {
            restore_terminal();
            app.shutdown();
            eprintln!("khala-tui: cannot set up the terminal: {e}");
            std::process::exit(1);
        }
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

    let result = run(&mut terminal, &mut app, &rx, args.reverse);
    restore_terminal();
    drop(terminal);
    app.shutdown();
    if let Err(e) = result {
        eprintln!("khala-tui: {e}");
        std::process::exit(1);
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
        assert!(!a.reverse && a.config.is_none());
        let a = args(&["--reverse", "--config", "x.ini"]).unwrap().unwrap();
        assert!(a.reverse);
        assert_eq!(a.config, Some(PathBuf::from("x.ini")));
        assert!(args(&["--help"]).unwrap().is_none());
        assert!(args(&["--config"]).is_err());
        assert!(args(&["--nope"]).is_err());
    }

    #[test]
    fn viewport_excludes_prompt_and_status() {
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
