//! Watching someone's screen: the encoded frames the core receives are handed to the window
//! as they are, and it decodes and draws them. One stream at a time.
//!
//! The window numbers each time it starts watching (`watch`). Stopping names the number,
//! and so does the `stream_ended` event, so a stop or an ending that belongs to an
//! earlier watch cannot end the one that replaced it.

use std::sync::Mutex;

use serde_json::json;
use tauri::{
    async_runtime::JoinHandle,
    ipc::{Channel, InvokeResponseBody},
    AppHandle, Emitter, Manager,
};
use tincan_core::{parse_key, parse_room, ApiError};

use crate::EVENT;

/// The stream being watched, if any: the window's number for it, and the task handing
/// frames over once there is one.
#[derive(Default)]
pub struct Watching(Mutex<Option<(u64, Option<JoinHandle<()>>)>>);

impl Watching {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(u64, Option<JoinHandle<()>>)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Makes `watch` the one being watched, ending whatever was.
    fn begin(&self, watch: u64) {
        let old = self.lock().replace((watch, None));
        // Ends the task and with it the receiver, which is what tells the other end.
        if let Some((_, Some(task))) = old {
            task.abort();
        }
    }

    /// Stops `watch`, if it is still the one being watched.
    fn end(&self, watch: u64) {
        let mut current = self.lock();
        if current.as_ref().is_some_and(|(id, _)| *id == watch) {
            if let Some((_, Some(task))) = current.take() {
                task.abort();
            }
        }
    }
}

/// Starts watching what `device` is showing in `room`. Each frame arrives on `frames` as
/// bytes: one of flags (1: a key frame), eight of when it was taken (microseconds, little
/// endian), then H.264 in Annex B form. `stream_ended` follows, with `watch`, if it stops
/// by itself.
#[tauri::command]
pub async fn stream_watch(
    app: AppHandle,
    room: String,
    device: String,
    watch: u64,
    frames: Channel<InvokeResponseBody>,
) -> Result<(), ApiError> {
    let node = crate::node(&app).ok_or_else(crate::locked)?;
    let watching = app.state::<Watching>();
    watching.begin(watch);
    let started = async {
        let (room, device) = (parse_room(&room)?, parse_key(&device)?);
        node.stream_watch(&room, &device).await
    };
    let mut incoming = match started.await {
        Ok(incoming) => incoming,
        Err(err) => {
            watching.end(watch);
            return Err(err.into());
        }
    };
    let events = app.clone();
    let mut current = watching.lock();
    // Overtaken while asking: dropping `incoming` tells the other end we are not watching.
    if current.as_ref().is_none_or(|(id, _)| *id != watch) {
        return Ok(());
    }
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
        let _ = events.emit(
            EVENT,
            json!({ "type": "stream_ended", "device": device, "watch": watch }),
        );
    });
    *current = Some((watch, Some(task)));
    Ok(())
}

/// Stops watching, if `watch` is still what is being watched.
#[tauri::command]
pub fn stream_unwatch(app: AppHandle, watch: u64) {
    app.state::<Watching>().end(watch);
}
