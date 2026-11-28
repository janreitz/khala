//! Phase 0.4 spike: does egui/winit give us a launcher window that behaves?
//!
//! Checks: borderless + transparent + always on top, positioned like the C++
//! config (x=0.25, y=0.03, width 0.5 of the monitor), resizes to content,
//! text field focused on show, Escape quits (or hides in --background mode),
//! Alt+Space toggles in --background mode (X11 and Windows only), and the
//! startup time to the first frame.
//!
//! Run as X11 client on a Wayland session: `env -u WAYLAND_DISPLAY khala-egui`

use eframe::egui;
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();

/// Primary monitor in physical desktop coordinates. egui only reports the
/// current monitor's size, not where it sits on the desktop, and with
/// several monitors the origin matters: (0, 0) may not be on any screen.
#[derive(Debug, Clone, Copy)]
struct MonitorRect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

/// Asks the X11 window manager to activate our window.
///
/// winit's `focus_window` sends `_NET_ACTIVE_WINDOW` with source indication 1
/// ("application") and no timestamp. GNOME's focus-stealing prevention
/// rejects that while another app has focus and only marks the window as
/// demanding attention. Source indication 2 ("pager") marks the request as
/// a direct user action, which is what a launcher hotkey is.
#[cfg(target_os = "linux")]
mod x11_activation {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt, EventMask};
    use x11rb::rust_connection::RustConnection;

    pub struct Activator {
        conn: RustConnection,
        root: u32,
        net_active_window: u32,
    }

    impl Activator {
        pub fn new() -> Option<Self> {
            let (conn, screen) = x11rb::connect(None).ok()?;
            let root = conn.setup().roots[screen].root;
            let net_active_window = conn
                .intern_atom(false, b"_NET_ACTIVE_WINDOW")
                .ok()?
                .reply()
                .ok()?
                .atom;
            Some(Self {
                conn,
                root,
                net_active_window,
            })
        }

        pub fn activate(&self, window: u32) {
            let event =
                ClientMessageEvent::new(32, window, self.net_active_window, [2, 0, 0, 0, 0]);
            let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
            if self.conn.send_event(false, self.root, mask, event).is_ok() {
                let _ = self.conn.flush();
            }
        }
    }
}

/// The X11 window id, if we're running as an X11 client.
#[cfg(target_os = "linux")]
fn x11_window_id(frame: &eframe::Frame) -> Option<u32> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(h) => Some(h.window as u32),
        RawWindowHandle::Xcb(h) => Some(h.window.get()),
        _ => None,
    }
}

/// Frames on which to (re)send the activation request after showing. We can't
/// wait for winit's focus event instead: under XWayland, winit doesn't get the
/// XInput2 FocusIn even when the X server's input focus is on our window.
const ACTIVATION_FRAMES: u32 = 5;

/// Whether winit will use its X11 backend (it prefers Wayland when available)
fn uses_x11() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_none()
}

/// Primary monitor via XRandR, like the C++ X11 backend.
///
/// Wayland clients can't position their windows, so there's nothing to
/// compute there. On Windows the primary monitor's origin is always (0, 0),
/// so egui's monitor size is enough.
#[cfg(target_os = "linux")]
fn primary_monitor() -> Option<MonitorRect> {
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt;
    if !uses_x11() {
        return None;
    }
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let monitors = conn
        .randr_get_monitors(root, true)
        .ok()?
        .reply()
        .ok()?
        .monitors;
    let m = monitors.iter().find(|m| m.primary).or(monitors.first())?;
    Some(MonitorRect {
        x: f32::from(m.x),
        y: f32::from(m.y),
        width: f32::from(m.width),
        height: f32::from(m.height),
    })
}

#[cfg(not(target_os = "linux"))]
fn primary_monitor() -> Option<MonitorRect> {
    None
}

const X_RATIO: f32 = 0.25;
const Y_RATIO: f32 = 0.03;
const WIDTH_RATIO: f32 = 0.5;
const FONT_SIZE: f32 = 16.0;
const INPUT_HEIGHT: f32 = 40.0;
const ITEM_HEIGHT: f32 = 30.0;
const MAX_ITEMS: usize = 15;
const FALLBACK_WIDTH: f32 = 900.0;

fn elapsed_ms() -> f64 {
    START.get().unwrap().elapsed().as_secs_f64() * 1000.0
}

struct Spike {
    query: String,
    selected: usize,
    background: bool,
    // Hotkey manager must stay alive for the registration to stay active
    _hotkey_manager: Option<GlobalHotKeyManager>,
    frames: u64,
    // Set by the hotkey thread and by our own show; consumed by the next frame
    activation_requested: Arc<AtomicBool>,
    activation_frames_left: u32,
    #[cfg(target_os = "linux")]
    activator: Option<x11_activation::Activator>,
    primary: Option<MonitorRect>,
    width: f32,
    placed: bool,
    last_size: egui::Vec2,
    focus_input: bool,
}

impl Spike {
    fn new(cc: &eframe::CreationContext<'_>, background: bool) -> Self {
        eprintln!("[{:7.1} ms] app created", elapsed_ms());
        let mut style = (*cc.egui_ctx.global_style()).clone();
        for font in style.text_styles.values_mut() {
            font.size = FONT_SIZE;
        }
        cc.egui_ctx.set_global_style(style);

        let activation_requested = Arc::new(AtomicBool::new(false));
        let hotkey_activation = activation_requested.clone();
        let hotkey_manager = background.then(|| {
            let manager = GlobalHotKeyManager::new().expect("hotkey manager");
            manager
                .register(HotKey::new(Some(Modifiers::ALT), Code::Space))
                .expect("register Alt+Space");
            // The ui callback doesn't run while hidden, so listen on our own
            // thread and wake the window from there.
            let ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                while let Ok(event) = GlobalHotKeyEvent::receiver().recv() {
                    if event.state != HotKeyState::Pressed {
                        continue;
                    }
                    eprintln!("[{:7.1} ms] hotkey", elapsed_ms());
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    hotkey_activation.store(true, Ordering::Release);
                    ctx.request_repaint();
                }
            });
            manager
        });

        Self {
            query: String::new(),
            selected: 0,
            background,
            _hotkey_manager: hotkey_manager,
            frames: 0,
            activation_requested,
            activation_frames_left: 0,
            #[cfg(target_os = "linux")]
            activator: None,
            primary: primary_monitor(),
            width: FALLBACK_WIDTH,
            placed: false,
            last_size: egui::Vec2::ZERO,
            focus_input: true,
        }
    }

    fn items(&self) -> Vec<String> {
        // Fake results: the count depends on the query, to exercise resizing
        let n = if self.query.is_empty() {
            0
        } else {
            40usize.saturating_sub(self.query.len() * 7)
        };
        (0..n)
            .map(|i| format!("/home/user/projects/{}/src/file_{i}.rs", self.query))
            .collect()
    }
}

impl eframe::App for Spike {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4] // Fully transparent outside the rounded frame
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.frames += 1;
        if self.frames <= 2 {
            eprintln!("[{:7.1} ms] frame {}", elapsed_ms(), self.frames);
        }

        // Place on the first frame, then reveal
        if !self.placed {
            let ppp = ctx
                .input(|i| i.viewport().native_pixels_per_point)
                .unwrap_or(1.0);
            if let Some(m) = self.primary {
                // Physical pixels -> egui points
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                    (m.x + m.width * X_RATIO) / ppp,
                    (m.y + m.height * Y_RATIO) / ppp,
                )));
                self.width = m.width * WIDTH_RATIO / ppp;
            } else if let Some(size) = ctx.input(|i| i.viewport().monitor_size) {
                self.width = size.x * WIDTH_RATIO;
            }
            eprintln!(
                "[{:7.1} ms] primary {:?}, pixels per point {ppp}, width {}",
                elapsed_ms(),
                self.primary,
                self.width
            );
            if !self.background {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                self.activation_requested.store(true, Ordering::Release);
            }
            self.placed = true;
        }

        if self.activation_requested.swap(false, Ordering::AcqRel) {
            self.activation_frames_left = ACTIVATION_FRAMES;
        }
        if self.activation_frames_left > 0 {
            self.activation_frames_left -= 1;
            #[cfg(target_os = "linux")]
            if let Some(window) = x11_window_id(frame) {
                if self.activator.is_none() {
                    self.activator = x11_activation::Activator::new();
                }
                if let Some(activator) = &self.activator {
                    activator.activate(window);
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = frame;
            // The first requests may arrive before the window manager has
            // mapped the window; keep a few frames coming
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }

        let items = self.items();
        let shown = items.len().min(MAX_ITEMS);
        let size = egui::vec2(self.width, INPUT_HEIGHT + shown as f32 * ITEM_HEIGHT + 8.0);
        if size != self.last_size {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            self.last_size = size;
        }

        // Keys
        let (esc, up, down) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
            )
        });
        if esc {
            eprintln!("[{:7.1} ms] escape", elapsed_ms());
            if self.background {
                self.query.clear();
                self.focus_input = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if down && self.selected + 1 < shown {
            self.selected += 1;
        }
        if up && self.selected > 0 {
            self.selected -= 1;
        }

        let visuals = ui.visuals().clone();
        egui::Frame::new()
            .fill(visuals.window_fill)
            .corner_radius(6.0)
            .inner_margin(4.0)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let input = ui.add_sized(
                    [ui.available_width(), INPUT_HEIGHT - 8.0],
                    egui::TextEdit::singleline(&mut self.query).hint_text("Search files"),
                );
                if self.focus_input || !input.has_focus() {
                    // Keep typing going to the input, as in the C++ launcher
                    input.request_focus();
                    self.focus_input = false;
                }
                if input.changed() {
                    self.selected = 0;
                }
                for (i, item) in items.iter().take(shown).enumerate() {
                    let selected = i == self.selected;
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), ITEM_HEIGHT),
                        egui::Sense::click(),
                    );
                    if selected || response.hovered() {
                        ui.painter()
                            .rect_filled(rect, 4.0, visuals.selection.bg_fill);
                    }
                    ui.painter().text(
                        rect.left_center() + egui::vec2(10.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        item,
                        egui::FontId::proportional(FONT_SIZE),
                        visuals.text_color(),
                    );
                    if response.clicked() {
                        self.selected = i;
                    }
                }
            });
    }
}

fn main() -> eframe::Result {
    START.get_or_init(Instant::now);
    let background = std::env::args().any(|a| a == "--background");

    if uses_x11() {
        // winit opens an XIM input context when a text field takes focus. If
        // XMODIFIERS names an XIM server that doesn't answer (e.g.
        // @im=ibus without ibus-x11 running), XCreateIC blocks the event loop
        // forever. Dead keys and compose still work via winit's xkb handling.
        // SAFETY: no other threads exist yet.
        unsafe { std::env::set_var("XMODIFIERS", "@im=none") };
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("khala")
            .with_title("khala")
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(false)
            // Hidden until positioned, so it doesn't flash at a default spot
            .with_visible(false)
            .with_inner_size([FALLBACK_WIDTH, INPUT_HEIGHT + 8.0]),
        ..Default::default()
    };
    eframe::run_native(
        "khala",
        options,
        Box::new(move |cc| Ok(Box::new(Spike::new(cc, background)))),
    )
}
