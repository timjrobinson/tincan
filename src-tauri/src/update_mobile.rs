//! The phone build's stand-in for `update.rs`. A phone app is updated by whatever installed
//! it, so there is nothing to check; the window still asks the same questions.

use serde::Serialize;
use tauri::AppHandle;

#[derive(Default)]
pub struct Pending;

#[derive(Serialize)]
pub struct AppInfo {
    version: String,
    updates: bool,
    update_ready: Option<String>,
}

pub fn spawn(_app: AppHandle) {}

#[tauri::command]
pub async fn app_info(app: AppHandle) -> Result<AppInfo, String> {
    Ok(AppInfo {
        version: app.package_info().version.to_string(),
        updates: false,
        update_ready: None,
    })
}

#[tauri::command]
pub async fn check_update() -> Result<Option<String>, String> {
    Ok(None)
}

#[tauri::command]
pub async fn install_update() -> Result<(), String> {
    Err("this build does not update itself".into())
}
