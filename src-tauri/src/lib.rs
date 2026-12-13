//! The desktop shell: starts the core, hands its commands and events to the window, and runs
//! the sound devices while in a voice channel.

use std::{path::PathBuf, sync::Arc};

use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, RunEvent};
use tincan_core::{ApiError, NetMode, Node, Session};

#[cfg(desktop)]
mod stream;
#[cfg(mobile)]
#[path = "stream_mobile.rs"]
mod stream;
#[cfg(desktop)]
mod tray;
#[cfg(desktop)]
mod tv;
#[cfg(desktop)]
mod update;
#[cfg(mobile)]
#[path = "update_mobile.rs"]
mod update;
mod voice;
mod watch;

const EVENT: &str = "tincan-event";

/// Where this copy keeps its data.
struct DataDir(PathBuf);

/// What hangs off a running core (events to the window, voice, the screen), started once.
struct Attached(std::sync::Once);

/// The running core, if the password has been given (or there is none).
fn node(app: &AppHandle) -> Option<Node> {
    app.try_state::<Arc<Session>>()?.node()
}

/// What a shell command answers when there is no core to ask.
fn locked() -> ApiError {
    ApiError {
        code: "locked",
        message: "Tincan is locked".into(),
    }
}

/// An error of the shell's own, in the form the core's have.
fn failure(err: impl std::fmt::Display) -> ApiError {
    ApiError {
        code: "error",
        message: err.to_string(),
    }
}

/// Whether an address is the app's own page: the built interface, or vite's in a debug
/// build.
fn ours(url: &tauri::Url) -> bool {
    match (url.scheme(), url.host_str()) {
        ("tauri", _) | ("about", _) => true,
        ("http" | "https", Some("tauri.localhost")) => true,
        // Vite, in a debug build. On a phone it is reached at the computer's address.
        ("http", Some(_)) => cfg!(debug_assertions) && url.port() == Some(1420),
        _ => false,
    }
}

/// Every command of the core, and `locked` and `unlock` before there is one.
#[tauri::command]
async fn api(app: AppHandle, cmd: String, args: Value) -> Result<Value, ApiError> {
    let session = app.state::<Arc<Session>>().inner().clone();
    let answer = session.invoke(&cmd, args).await?;
    attach(&app);
    Ok(answer)
}

/// Starts everything that hangs off the core, the first time there is one.
fn attach(app: &AppHandle) {
    let Some(node) = node(app) else { return };
    app.state::<Attached>().0.call_once(|| {
        forward_events(&node, app.clone());
        stream::spawn(node.clone(), app.clone());
        voice::spawn(node, app.clone());
    });
}

fn forward_events(node: &Node, app: AppHandle) {
    let mut events = node.subscribe();
    tauri::async_runtime::spawn(async move {
        // Ends when the core does. One that fell behind is told to fetch everything again.
        while let Some(event) = tincan_core::next_event(&mut events).await {
            let _ = app.emit(EVENT, &event);
        }
        // Nobody is speaking once there is no core: the voice session is not told of
        // the end in time to say so itself.
        let _ = app.emit(EVENT, serde_json::json!({ "type": "speaking", "ids": [] }));
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt::init();
    // The AppImage carries its own WebKit, whose GPU buffer sharing does not get along with
    // every distro's graphics stack (a blank window on SteamOS and other Arch-based systems).
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPIMAGE").is_some()
        && std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none()
    {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    let builder = tauri::Builder::default();
    // Starting Tincan while it is already running, perhaps hidden in the tray, brings its
    // window back rather than starting a second copy on the same data. Not with
    // TINCAN_DATA_DIR, which is how a second identity is run on purpose.
    #[cfg(desktop)]
    let builder = if std::env::var_os("TINCAN_DATA_DIR").is_none() {
        builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::show(app)
        }))
    } else {
        builder
    };
    let builder = builder.plugin(tauri_plugin_opener::init()).plugin(
        // The window shows the app and nothing else. A link that gets past the
        // interface (which opens links in the browser) must not load in its place:
        // whatever is in the window can call every command.
        tauri::plugin::Builder::<tauri::Wry>::new("stay")
            .on_navigation(|_webview, url| ours(url))
            .build(),
    );
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(tray::Tray::default())
        .on_window_event(tray::on_window_event);
    let app = builder
        .manage(update::Pending::default())
        .manage(Attached(std::sync::Once::new()))
        .manage(std::sync::Arc::new(stream::Showing::default()))
        .manage(watch::Watching::default())
        .setup(|app| {
            // Set TINCAN_DATA_DIR to run a second, separate identity on the same computer.
            let data_dir = match std::env::var_os("TINCAN_DATA_DIR") {
                Some(dir) => PathBuf::from(dir),
                None => app.path().app_data_dir()?,
            };
            // A phone is likely to be on a metered connection: data saver starts on there.
            let session = Arc::new(Session::new(
                data_dir.clone(),
                NetMode::Default,
                cfg!(mobile),
            ));
            app.manage(DataDir(data_dir));
            app.manage(session.clone());
            // With a password set there is no core until the window has given it. If it
            // cannot start for another reason the window is told why when it asks.
            if let Err(err) = tauri::async_runtime::block_on(session.start()) {
                tracing::error!("could not start: {err}");
            }
            attach(app.handle());
            update::spawn(app.handle().clone());
            // In Steam's game mode a window hidden to the tray could not be got back.
            #[cfg(desktop)]
            if tv::active() {
                tv::setup(app.handle());
            } else {
                tray::setup(app.handle());
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            api,
            voice::audio_devices,
            stream::stream_info,
            stream::stream_start,
            stream::stream_stop,
            watch::stream_watch,
            watch::stream_unwatch,
            update::app_info,
            update::check_update,
            update::install_update
        ])
        .build(tauri::generate_context!())
        .expect("failed to start Tincan");
    app.run(|app, event| {
        // Clicking the Dock icon while the window is hidden.
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen { .. } = event {
            tray::show(app);
        }
        if let RunEvent::Exit = event {
            // The microphone and speakers first, so that nothing is recorded past here.
            voice::stop(app);
            // The screen and the graphics card are let go of before the process ends.
            #[cfg(desktop)]
            app.state::<std::sync::Arc<stream::Showing>>().shutdown();
            if let Some(session) = app.try_state::<Arc<Session>>() {
                tauri::async_runtime::block_on(session.shutdown());
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_window_stays_on_the_app() {
        let ours = |url: &str| super::ours(&url.parse().unwrap());
        assert!(ours("tauri://localhost/index.html"));
        assert!(ours("http://tauri.localhost/"));
        assert!(ours("https://tauri.localhost/"));
        assert!(!ours("https://example.com/"));
        assert!(!ours("http://tauri.localhost.example.com/"));
        assert!(!ours("file:///etc/passwd"));
        assert!(!ours("http://localhost:8080/"));
        assert_eq!(ours("http://localhost:1420/"), cfg!(debug_assertions));
    }
}
