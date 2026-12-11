//! Watching someone's screen: the encoded frames the core receives are handed to the window
//! as they are, and it decodes and draws them. One stream at a time.

use std::sync::Mutex;

use serde_json::json;
use tauri::{
    async_runtime::JoinHandle,
    ipc::{Channel, InvokeResponseBody},
    AppHandle, Emitter, Manager,
};
use tincan_core::Node;

use crate::EVENT;

/// The stream being watched, if any.
#[derive(Default)]
pub struct Watching(Mutex<Option<JoinHandle<()>>>);

impl Watching {
    fn replace(&self, task: Option<JoinHandle<()>>) {
        let old = std::mem::replace(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()), task);
        // Ends the task and with it the receiver, which is what tells the other end.
        if let Some(old) = old {
            old.abort();
        }
    }
}

/// Starts watching what `device` is showing in `room`. Each frame arrives on `frames` as
/// bytes: one of flags (1: a key frame), eight of when it was taken (microseconds, little
/// endian), then H.264 in Annex B form. `stream_ended` follows if it stops by itself.
#[tauri::command]
pub async fn stream_watch(
    app: AppHandle,
    room: String,
    device: String,
    frames: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    let node = app.try_state::<Node>().ok_or("Tincan is locked")?;
    let watching = app.state::<Watching>();
    watching.replace(None);
    let mut incoming = node
        .stream_watch(&room, &device)
        .await
        .map_err(|err| format!("{err:#}"))?;
    let events = app.clone();
    let task = tauri::async_runtime::spawn(async move {
        while let Some(frame) = incoming.recv().await {
            let mut bytes = Vec::with_capacity(9 + frame.data.len());
            bytes.push(frame.key as u8);
            bytes.extend_from_slice(&frame.ts.to_le_bytes());
            bytes.extend_from_slice(&frame.data);
            if frames.send(InvokeResponseBody::Raw(bytes)).is_err() {
                break;
            }
        }
        let _ = events.emit(EVENT, json!({ "type": "stream_ended", "device": device }));
    });
    watching.replace(Some(task));
    Ok(())
}

#[tauri::command]
pub fn stream_unwatch(app: AppHandle) {
    app.state::<Watching>().replace(None);
}
