//! Keeps the app up to date: looks for a newer release, downloads it in the background, and
//! installs it when the user agrees to restart.
//!
//! Release builds are told where to look through `TINCAN_UPDATE_URL` at compile time (the
//! release workflow sets it). Builds without it, such as local ones, never check.

use std::time::Duration;

use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};
use tincan_core::{ApiError, Session};
use tokio::sync::Mutex;

use crate::EVENT;

const FEED: Option<&str> = option_env!("TINCAN_UPDATE_URL");
const FIRST_CHECK: Duration = Duration::from_secs(15);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// A downloaded and verified update, waiting for a restart.
#[derive(Default)]
pub struct Pending {
    ready: std::sync::Mutex<Option<(Update, Vec<u8>)>>,
    /// Held while looking and downloading, so that a check by hand and the one in the
    /// background never download twice. Not held by anything that only asks what is ready.
    checking: Mutex<()>,
}

impl Pending {
    fn ready(&self) -> std::sync::MutexGuard<'_, Option<(Update, Vec<u8>)>> {
        self.ready.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn version(&self) -> Option<String> {
        self.ready()
            .as_ref()
            .map(|(update, _)| update.version.clone())
    }
}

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
    let _one_at_a_time = pending.checking.lock().await;
    if let Some(version) = pending.version() {
        return Ok(Some(version));
    }
    let updater = app
        .updater_builder()
        .endpoints(vec![feed.parse()?])?
        // A download that stalls must not hold up every later check for good.
        .timeout(DOWNLOAD_TIMEOUT)
        .build()?;
    let Some(update) = updater.check().await? else {
        return Ok(None);
    };
    let bytes = update.download(|_, _| {}, || {}).await?;
    let version = update.version.clone();
    tracing::info!("update {version} downloaded and verified");
    *pending.ready() = Some((update, bytes));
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
pub async fn app_info(app: AppHandle) -> Result<AppInfo, ApiError> {
    Ok(AppInfo {
        version: app.package_info().version.to_string(),
        updates: FEED.is_some(),
        update_ready: app.state::<Pending>().version(),
    })
}

/// Checks now. Returns the version ready to install, or nothing if already up to date.
#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<Option<String>, ApiError> {
    fetch(&app)
        .await
        .map_err(|err| crate::failure(format!("{err:#}")))
}

/// Installs the downloaded update and restarts into it.
#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), ApiError> {
    let Some((update, bytes)) = app.state::<Pending>().ready().take() else {
        return Err(crate::failure("no update has been downloaded"));
    };
    let goodbye = || async {
        // Say goodbye to peers properly.
        if let Some(session) = app.try_state::<std::sync::Arc<Session>>() {
            session.shutdown().await;
        }
    };
    // On Windows installing ends the app by itself, so the goodbye has to come first.
    // Everywhere else it comes after, so that an install that fails leaves the app as
    // it was, with its core running.
    if cfg!(windows) {
        goodbye().await;
    }
    if let Err(err) = update.install(&bytes) {
        tracing::error!("could not install the update: {err}");
        if cfg!(windows) {
            // The core has been stopped: start again as we are, rather than sit there dead.
            app.restart();
        }
        *app.state::<Pending>().ready() = Some((update, bytes));
        return Err(crate::failure(format!(
            "Could not install the update ({err}). Download the new version from the releases page instead."
        )));
    }
    goodbye().await;
    app.restart()
}
