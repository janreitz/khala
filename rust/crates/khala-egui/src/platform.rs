//! Windowing-system specifics: X11 monitor lookup and window activation.
//! Everything here is a no-op or `None` on Wayland and Windows, where
//! winit's own handling is enough.

/// Primary monitor in physical desktop coordinates. egui only reports the
/// current monitor's size, not where it sits on the desktop, and with
/// several monitors the origin matters: (0, 0) may not be on any screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Whether we run on X11, including XWayland. Wayland clients can't position
/// their own windows (and GNOME has no layer-shell), so like the C++ build we
/// prefer X11 whenever there is a display for it; see [`force_x11`].
pub fn uses_x11() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("DISPLAY").is_some()
}

/// Makes winit use X11 even where it would pick Wayland
#[cfg(target_os = "linux")]
pub fn force_x11(options: &mut eframe::NativeOptions) {
    use winit::platform::x11::EventLoopBuilderExtX11;
    if uses_x11() {
        options.event_loop_builder = Some(Box::new(|builder| {
            builder.with_x11();
        }));
    }
}

#[cfg(not(target_os = "linux"))]
pub fn force_x11(_options: &mut eframe::NativeOptions) {}

/// Call before any other thread exists.
pub fn prepare_environment() {
    if uses_x11() {
        // winit opens an XIM input context when a text field takes focus. If
        // XMODIFIERS names an XIM server that doesn't answer (e.g.
        // @im=ibus without ibus-x11 running), XCreateIC blocks the event loop
        // forever. Dead keys and compose still work via winit's xkb handling.
        // SAFETY: no other threads exist yet.
        unsafe { std::env::set_var("XMODIFIERS", "@im=none") };
    }
}

/// Primary monitor via XRandR, like the C++ X11 backend.
///
/// Wayland clients can't position their windows, so there's nothing to
/// compute there. On Windows the primary monitor's origin is always (0, 0),
/// so egui's monitor size is enough.
#[cfg(target_os = "linux")]
pub fn primary_monitor() -> Option<MonitorRect> {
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
pub fn primary_monitor() -> Option<MonitorRect> {
    None
}

/// Asks the window manager to give our window the input focus.
///
/// winit's `focus_window` sends `_NET_ACTIVE_WINDOW` with source indication 1
/// ("application") and no timestamp. GNOME's focus-stealing prevention
/// rejects that while another app has focus and only marks the window as
/// demanding attention. Source indication 2 ("pager") marks the request as
/// a direct user action, which is what a launcher hotkey is.
#[derive(Default)]
pub struct Activator {
    #[cfg(target_os = "linux")]
    x11: Option<x11::Activator>,
}

impl Activator {
    /// Sends the activation request (X11 only; elsewhere winit's
    /// `ViewportCommand::Focus` does the job).
    pub fn activate(&mut self, frame: &eframe::Frame) {
        #[cfg(target_os = "linux")]
        if let Some(window) = x11_window_id(frame) {
            if self.x11.is_none() {
                self.x11 = x11::Activator::new();
            }
            if let Some(activator) = &self.x11 {
                activator.activate(window);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = frame;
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

#[cfg(target_os = "linux")]
mod x11 {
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
