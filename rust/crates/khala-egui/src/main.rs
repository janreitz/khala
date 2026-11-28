//! The khala window: an eframe frontend for the `khala-app` model.
//!
//! Borderless, transparent, always on top; positioned and sized from the
//! config like the C++ windows. The app model owns all input handling, so
//! this crate only translates events ([`keymap`]), computes layout
//! ([`metrics`]) and paints ([`render`]).

// A GUI app: no console window next to it on Windows
#![cfg_attr(windows, windows_subsystem = "windows")]

mod frontend;
mod hotkey;
mod keymap;
mod metrics;
mod platform;
mod render;
mod spans;

use eframe::egui;
use frontend::{Frontend, Shared};
use khala_app::{App, AppOptions};
use khala_core::config::{Config, load_config};
use std::sync::Arc;

const FALLBACK_WIDTH: f32 = 900.0;

fn main() -> eframe::Result {
    platform::prepare_environment();

    let loaded = load_config(&Config::default_path());
    let config = loaded.config;
    let startup_errors = loaded.warnings;

    let mut options = eframe::NativeOptions {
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
            .with_inner_size([FALLBACK_WIDTH, 48.0]),
        ..Default::default()
    };
    platform::force_x11(&mut options);
    eframe::run_native(
        "khala",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            // Nothing but our own painting may show up on screen
            let mut style = (*ctx.global_style()).clone();
            style.visuals.panel_fill = egui::Color32::TRANSPARENT;
            style.visuals.window_fill = egui::Color32::TRANSPARENT;
            ctx.set_global_style(style);

            // Background mode needs a global hotkey. Where it can't be
            // registered (Wayland, or the key is taken), fall back to a
            // normal window, like the C++.
            let shared = Arc::new(Shared::default());
            let mut hotkey_manager = None;
            let mut background = false;
            if config.background_mode {
                match hotkey::register(config.hotkey) {
                    Ok(manager) => {
                        hotkey_manager = Some(manager);
                        background = true;
                        frontend::spawn_hotkey_listener(ctx.clone(), Arc::clone(&shared));
                    }
                    Err(e) => eprintln!(
                        "Failed to register global hotkey {}: {e} - disabling background mode",
                        config.hotkey
                    ),
                }
            }
            shared
                .visible
                .store(!background, std::sync::atomic::Ordering::Release);

            let notify_ctx = ctx;
            let app = App::new(
                config,
                AppOptions {
                    background_mode_active: background,
                    startup_errors,
                    ..Default::default()
                },
                Arc::new(move || notify_ctx.request_repaint()),
            );
            Ok(Box::new(Frontend::new(
                app,
                shared,
                hotkey_manager,
                background,
            )))
        }),
    )
}
