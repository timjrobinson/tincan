//! Phones can watch a screen being shown but not show their own: the same commands as
//! `stream.rs`, saying so.

use serde_json::{json, Value};
use tauri::AppHandle;
use tincan_core::{ApiError, Node};

#[derive(Default)]
pub struct Showing;

impl Showing {
    pub fn shutdown(&self) {}
}

#[tauri::command]
pub async fn stream_info(_app: AppHandle) -> Value {
    json!({ "supported": false, "sources": [], "game": null })
}

#[tauri::command]
pub async fn stream_start(
    _app: AppHandle,
    _source: Option<String>,
    _title: Option<String>,
) -> Result<(), ApiError> {
    Err(crate::failure("this device cannot show its screen"))
}

#[tauri::command]
pub async fn stream_stop(_app: AppHandle) {}

pub fn spawn(_node: Node, _app: AppHandle) {}
