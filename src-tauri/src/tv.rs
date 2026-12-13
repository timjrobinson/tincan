//! Steam's game mode on a Steam Machine or Steam Deck. There the app runs inside gamescope,
//! which shows one window stretched over the whole screen: a window of our usual size is
//! scaled up with bars beside it, and there is no desktop to show a tray icon on.

use tauri::{AppHandle, Manager, WebviewWindow, WindowEvent};

/// How tall the interface is laid out, in its own pixels, however many the screen has. A
/// television is looked at from across the room, so a 4K one gets large text, not more of it.
const LAYOUT_HEIGHT: f64 = 800.0;

pub fn active() -> bool {
    cfg!(target_os = "linux")
        && (std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some()
            || std::env::var("XDG_CURRENT_DESKTOP")
                .is_ok_and(|d| d.eq_ignore_ascii_case("gamescope")))
}

fn fit(window: &WebviewWindow) {
    let (Ok(size), Ok(scale)) = (window.inner_size(), window.scale_factor()) else {
        return;
    };
    let zoom = (f64::from(size.height) / scale / LAYOUT_HEIGHT).clamp(1.0, 4.0);
    let _ = window.set_zoom(zoom);
}

/// Fills the screen and keeps the interface readable at its resolution.
pub fn setup(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let _ = window.set_fullscreen(true);
    fit(&window);
    let resized = window.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::Resized(_) = event {
            fit(&resized);
        }
    });
}
