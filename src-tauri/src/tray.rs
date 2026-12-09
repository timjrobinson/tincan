//! Closing the window leaves Tincan running, so messages keep arriving and a voice channel
//! stays connected. The tray icon brings the window back, or quits for real.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, Window, WindowEvent,
};

/// Whether there is a tray icon. Without one, closing the window has to quit: there would be
/// nothing left to click.
#[derive(Default)]
pub struct Tray(AtomicBool);

pub fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub fn setup(app: &AppHandle) {
    let built = (|| -> tauri::Result<_> {
        let open = MenuItem::with_id(app, "open", "Open Tincan", true, None::<&str>)?;
        let quit = MenuItem::with_id(app, "quit", "Quit Tincan", true, None::<&str>)?;
        let menu = Menu::with_items(app, &[&open, &quit])?;
        let mut tray = TrayIconBuilder::with_id("main")
            .tooltip("Tincan")
            .menu(&menu)
            // A left click opens the window; the menu is on the right button. (Linux trays
            // report no clicks and always show the menu.)
            .show_menu_on_left_click(false)
            .on_menu_event(|app, event| match event.id.as_ref() {
                "open" => show(app),
                "quit" => app.exit(0),
                _ => {}
            })
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    show(tray.app_handle());
                }
            });
        if let Some(icon) = app.default_window_icon() {
            tray = tray.icon(icon.clone());
        }
        tray.build(app)
    })();
    match built {
        Ok(_) => app.state::<Tray>().0.store(true, Ordering::Relaxed),
        Err(err) => tracing::warn!("no tray icon, so closing the window will quit: {err}"),
    }
}

/// Hides the window instead of closing it.
pub fn on_window_event(window: &Window, event: &WindowEvent) {
    if let WindowEvent::CloseRequested { api, .. } = event {
        if window.state::<Tray>().0.load(Ordering::Relaxed) {
            api.prevent_close();
            let _ = window.hide();
        }
    }
}
