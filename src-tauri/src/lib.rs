//! The desktop shell: starts the core, hands its commands and events to the window, and runs
//! the sound devices while in a voice channel.

use std::path::PathBuf;

use tincan_core::{Config, NetMode, Node};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, RunEvent};
use tokio::sync::broadcast::error::RecvError;

#[cfg(desktop)]
mod update;
#[cfg(mobile)]
#[path = "update_mobile.rs"]
mod update;
#[cfg(desktop)]
mod tray;
#[cfg(desktop)]
mod tv;
#[cfg(desktop)]
mod stream;
#[cfg(mobile)]
#[path = "stream_mobile.rs"]
mod stream;
mod voice;
mod watch;

const EVENT: &str = "tincan-event";

/// Where this copy keeps its data.
struct DataDir(PathBuf);

#[tauri::command]
async fn api(app: AppHandle, cmd: String, args: Value) -> Result<Value, String> {
    // With a password set there is no core until it has been given: these two commands are
    // answered here, and are all that works before.
    let node = app.try_state::<Node>();
    match (cmd.as_str(), node) {
        ("locked", node) => Ok(json!(node.is_none())),
        ("unlock", Some(_)) => Ok(Value::Null),
        ("unlock", None) => {
            let password = args["password"].as_str().unwrap_or_default().to_string();
            start(&app, Some(password))
                .await
                .map(|()| Value::Null)
                .map_err(|err| format!("{err:#}"))
        }
        (_, None) => Err("Tincan is locked".into()),
        (_, Some(node)) => tincan_core::dispatch(&node, &cmd, args)
            .await
            .map_err(|err| format!("{err:#}")),
    }
}

/// Starts the core and everything that hangs off it.
async fn start(app: &AppHandle, password: Option<String>) -> anyhow::Result<()> {
    let node = Node::spawn(Config {
        data_dir: app.state::<DataDir>().0.clone(),
        net: NetMode::Default,
        // A phone is likely to be on a metered connection.
        data_saver: cfg!(mobile),
        password,
    })
    .await?;
    if !app.manage(node.clone()) {
        // Unlocked twice at once: the first one stands.
        node.shutdown().await;
        return Ok(());
    }
    forward_events(&node, app.clone());
    stream::spawn(node.clone(), app.clone());
    voice::spawn(node, app.clone());
    Ok(())
}

fn forward_events(node: &Node, app: AppHandle) {
    let mut events = node.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    let _ = app.emit(EVENT, &event);
                }
                // Fell behind: have the window fetch everything again.
                Err(RecvError::Lagged(_)) => {
                    let _ = app.emit(EVENT, json!({ "type": "resync" }));
                }
                Err(RecvError::Closed) => break,
            }
        }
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
    let builder = builder.plugin(tauri_plugin_opener::init());
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(tray::Tray::default())
        .on_window_event(tray::on_window_event);
    let app = builder
        .manage(update::Pending::default())
        .manage(std::sync::Arc::new(stream::Showing::default()))
        .manage(watch::Watching::default())
        .setup(|app| {
            // Set TINCAN_DATA_DIR to run a second, separate identity on the same computer.
            let data_dir = match std::env::var_os("TINCAN_DATA_DIR") {
                Some(dir) => PathBuf::from(dir),
                None => app.path().app_data_dir()?,
            };
            let locked = tincan_core::locked(&data_dir)?;
            app.manage(DataDir(data_dir));
            if !locked {
                tauri::async_runtime::block_on(start(app.handle(), None))?;
            }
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
            if let Some(node) = app.try_state::<Node>() {
                tauri::async_runtime::block_on(node.shutdown());
            }
        }
    });
}
