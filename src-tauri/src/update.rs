//! Keeps the app up to date: looks for a newer release, downloads it in the background, and
//! installs it when the user agrees to restart.
//!
//! Release builds are told where to look through `OPENGC_UPDATE_URL` at compile time (the
//! release workflow sets it). Builds without it, such as local ones, never check.

use std::time::Duration;

use opengc_core::Node;
use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::Mutex;

use crate::EVENT;

const FEED: Option<&str> = option_env!("OPENGC_UPDATE_URL");
const FIRST_CHECK: Duration = Duration::from_secs(15);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// A downloaded and verified update, waiting for a restart.
#[derive(Default)]
pub struct Pending(Mutex<Option<(Update, Vec<u8>)>>);

#[derive(Serialize)]
pub struct AppInfo {
    version: String,
    /// Whether this build knows where to look for updates.
    updates: bool,
    /// The version that is downloaded and ready to install, if any.
    update_ready: Option<String>,
}

/// Returns the version that is ready to install, downloading it first if there is a new one.
async fn fetch(app: &AppHandle) -> anyhow::Result<Option<String>> {
    let Some(feed) = FEED else { return Ok(None) };
    let pending = app.state::<Pending>();
    // Held throughout, so a manual check and the background one never download twice.
    let mut slot = pending.0.lock().await;
    if let Some((update, _)) = slot.as_ref() {
        return Ok(Some(update.version.clone()));
    }
    let updater = app
        .updater_builder()
        .endpoints(vec![feed.parse()?])?
        .build()?;
    let Some(update) = updater.check().await? else {
        return Ok(None);
    };
    let bytes = update.download(|_, _| {}, || {}).await?;
    let version = update.version.clone();
    tracing::info!("update {version} downloaded and verified");
    *slot = Some((update, bytes));
    let _ = app.emit(EVENT, json!({ "type": "update_ready", "version": version }));
    Ok(Some(version))
}

pub fn spawn(app: AppHandle) {
    if FEED.is_none() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            if let Err(err) = fetch(&app).await {
                tracing::warn!("update check failed: {err:#}");
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

#[tauri::command]
pub async fn app_info(app: AppHandle) -> Result<AppInfo, String> {
    let pending = app.state::<Pending>();
    let update_ready = pending
        .0
        .lock()
        .await
        .as_ref()
        .map(|(update, _)| update.version.clone());
    Ok(AppInfo {
        version: app.package_info().version.to_string(),
        updates: FEED.is_some(),
        update_ready,
    })
}

/// Checks now. Returns the version ready to install, or nothing if already up to date.
#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<Option<String>, String> {
    fetch(&app).await.map_err(|err| format!("{err:#}"))
}

async fn install(app: &AppHandle) -> Result<(), String> {
    let Some((update, bytes)) = app.state::<Pending>().0.lock().await.take() else {
        return Err("no update has been downloaded".into());
    };
    // Say goodbye to peers properly: on Windows the installer ends the app by itself.
    if let Some(node) = app.try_state::<Node>() {
        node.shutdown().await;
    }
    update.install(bytes).map_err(|err| {
        format!("Could not install the update ({err}). Download the new version from the releases page instead.")
    })?;
    app.restart()
}

/// Installs the downloaded update and restarts into it.
#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    install(&app).await
}
