//! The eframe application: owns the window and drives [`khala_app::App`].

use crate::keymap::EventTranslator;
use crate::metrics::Metrics;
use crate::platform::{Activator, MonitorRect, primary_monitor};
use crate::render;
use eframe::egui;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use khala_app::{App, FrontendRequest, Input};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Frames on which to (re)send the activation request after showing. We can't
/// wait for winit's focus event instead: under XWayland, winit doesn't get the
/// XInput2 FocusIn even when the X server's input focus is on our window.
const ACTIVATION_FRAMES: u32 = 5;
const FALLBACK_WIDTH: f32 = 900.0;
const FALLBACK_SCREEN_HEIGHT: f32 = 1080.0;

/// State shared with the hotkey thread. While the window is hidden the ui
/// callback doesn't run, so the thread has to show the window itself.
#[derive(Default)]
pub struct Shared {
    pub visible: AtomicBool,
    /// The hotkey was pressed while visible: the next frame hands it to the
    /// app (which asks to hide)
    toggle_pending: AtomicBool,
    /// Window was just shown: ask the window manager for focus
    activate: AtomicBool,
}

/// Spawns the thread that turns global hotkey presses into show/toggle
pub fn spawn_hotkey_listener(ctx: egui::Context, shared: Arc<Shared>) {
    std::thread::spawn(move || {
        while let Ok(event) = GlobalHotKeyEvent::receiver().recv() {
            if event.state != HotKeyState::Pressed {
                continue;
            }
            if shared.visible.swap(true, Ordering::AcqRel) {
                shared.toggle_pending.store(true, Ordering::Release);
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                shared.activate.store(true, Ordering::Release);
            }
            ctx.request_repaint();
        }
    });
}

pub struct Frontend {
    /// `None` once shut down
    app: Option<App>,
    shared: Arc<Shared>,
    /// Must stay alive for the registration to stay active
    _hotkey_manager: Option<GlobalHotKeyManager>,
    background: bool,
    metrics: Metrics,
    translator: EventTranslator,
    activator: Activator,
    activation_frames_left: u32,
    primary: Option<MonitorRect>,
    width: f32,
    max_window_height: f32,
    placed: bool,
    quitting: bool,
    last_size: egui::Vec2,
    last_viewport: Option<usize>,
}

impl Frontend {
    pub fn new(
        app: App,
        shared: Arc<Shared>,
        hotkey_manager: Option<GlobalHotKeyManager>,
        background: bool,
    ) -> Self {
        let metrics = Metrics::new(app.config().font_size);
        Self {
            app: Some(app),
            shared,
            _hotkey_manager: hotkey_manager,
            background,
            metrics,
            translator: EventTranslator::default(),
            activator: Activator::default(),
            activation_frames_left: 0,
            primary: primary_monitor(),
            width: FALLBACK_WIDTH,
            max_window_height: FALLBACK_SCREEN_HEIGHT * 0.6,
            placed: false,
            quitting: false,
            last_size: egui::Vec2::ZERO,
            last_viewport: None,
        }
    }

    /// Positions and sizes the window on the first frame
    fn place(&mut self, ctx: &egui::Context) {
        let config = self.app.as_ref().map(|a| a.config().clone());
        let Some(config) = config else { return };
        let ppp = ctx
            .input(|i| i.viewport().native_pixels_per_point)
            .unwrap_or(1.0);
        let screen_height;
        if let Some(m) = self.primary {
            // Physical pixels -> egui points
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                (m.x + m.width * config.x_position as f32) / ppp,
                (m.y + m.height * config.y_position as f32) / ppp,
            )));
            self.width = m.width * config.width_ratio as f32 / ppp;
            screen_height = m.height / ppp;
        } else if let Some(size) = ctx.input(|i| i.viewport().monitor_size) {
            self.width = size.x * config.width_ratio as f32;
            screen_height = size.y;
        } else {
            screen_height = FALLBACK_SCREEN_HEIGHT;
        }
        self.max_window_height = screen_height * config.height_ratio as f32;
        if !self.background {
            self.show(ctx);
        }
        self.placed = true;
    }

    fn show(&mut self, ctx: &egui::Context) {
        self.shared.visible.store(true, Ordering::Release);
        self.shared.activate.store(true, Ordering::Release);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Hides first, then lets the app reset for the next activation
    fn hide(&mut self, ctx: &egui::Context) {
        self.shared.visible.store(false, Ordering::Release);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        if let Some(app) = &mut self.app {
            app.on_hidden();
        }
        // Next time it's shown it should already have the empty size
        self.apply_size(ctx);
    }

    /// Hides right away so quitting feels instant; saving and stopping the
    /// indexer happen in `on_exit`, after the window is gone.
    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        self.shared.visible.store(false, Ordering::Release);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        ctx.request_repaint();
    }

    fn handle_request(&mut self, ctx: &egui::Context, request: FrontendRequest) {
        match request {
            FrontendRequest::Quit => self.quit(ctx),
            FrontendRequest::Hide => self.hide(ctx),
            FrontendRequest::ToggleVisibility => {
                if self.shared.visible.load(Ordering::Acquire) {
                    self.hide(ctx);
                } else {
                    self.show(ctx);
                }
            }
        }
    }

    fn max_visible(&self) -> usize {
        self.metrics.max_visible_items(self.max_window_height)
    }

    /// Requests the content-sized window, but only when the size changed
    fn apply_size(&mut self, ctx: &egui::Context) {
        let Some(app) = &self.app else { return };
        let height = self
            .metrics
            .window_height(app.state().items.len(), self.max_visible());
        let size = egui::vec2(self.width, height);
        if size != self.last_size {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            self.last_size = size;
        }
    }

    fn activate_if_needed(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.shared.activate.swap(false, Ordering::AcqRel) {
            self.activation_frames_left = ACTIVATION_FRAMES;
        }
        if self.activation_frames_left > 0 {
            self.activation_frames_left -= 1;
            self.activator.activate(frame);
            // The first requests may arrive before the window manager has
            // mapped the window; keep a few frames coming
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    /// Feeds this frame's events to the app. Returns the requests it made.
    fn process_input(&mut self, ctx: &egui::Context) -> Vec<FrontendRequest> {
        let mut requests = Vec::new();
        let Some(app) = self.app.as_mut() else {
            return requests;
        };

        if self.shared.toggle_pending.swap(false, Ordering::AcqRel) {
            requests.extend(app.handle(Input::GlobalHotkey));
        }
        app.poll_results();

        let max_visible = self.metrics.max_visible_items(self.max_window_height);
        if self.last_viewport != Some(max_visible) {
            self.last_viewport = Some(max_visible);
            requests.extend(app.handle(Input::Viewport {
                max_visible_items: max_visible,
            }));
        }

        let events = ctx.input(|i| i.events.clone());
        let metrics = self.metrics;
        let width = self.width;
        'events: for event in &events {
            let inputs = {
                let state = app.state();
                self.translator
                    .translate(event, metrics.item_height(), |pos| {
                        if pos.x < 0.0 || pos.x > width {
                            return None;
                        }
                        metrics.item_at(pos.y, state.visible_offset, state.items.len(), max_visible)
                    })
            };
            for input in inputs {
                requests.extend(app.handle(input));
                // After quitting or hiding, the rest of the batch is moot
                if !requests.is_empty() {
                    break 'events;
                }
            }
        }
        requests
    }
}

impl eframe::App for Frontend {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4] // Fully transparent outside the rounded frame
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.quitting {
            return;
        }
        if !self.placed {
            self.place(&ctx);
        }
        self.activate_if_needed(&ctx, frame);

        for request in self.process_input(&ctx) {
            self.handle_request(&ctx, request);
            if self.quitting {
                return;
            }
        }
        self.apply_size(&ctx);

        if let Some(app) = &self.app {
            render::draw(ui, app, &self.metrics, self.width, self.max_visible());
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Exactly once; the window is already gone, so the time this takes
        // (saving history and config, stopping the scan) isn't felt
        if let Some(app) = self.app.take() {
            app.shutdown();
        }
    }
}
