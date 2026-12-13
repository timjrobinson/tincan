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
use tincan_core::{parse_device, parse_room, ApiError};

use crate::EVENT;

#[derive(Default)]
pub struct Watching(Mutex<State>);

#[derive(Default)]
struct State {
    /// The stream being watched, if any: the window's number for it, and the task
    /// handing frames over once there is one.
    current: Option<(u64, Option<JoinHandle<()>>)>,
    /// The highest number begun or ended. The window counts upwards, and its commands
    /// can arrive out of order: a start is a command that runs on its own task, a stop
    /// is not. A start numbered at or below this has been overtaken and does nothing.
    seen: u64,
}

impl Watching {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Makes `watch` the one being watched, ending whatever was. False if a later start,
    /// or its own stop, got here first.
    fn begin(&self, watch: u64) -> bool {
        let mut state = self.lock();
        if watch <= state.seen {
            return false;
        }
        state.seen = watch;
        // Ends the task and with it the receiver, which is what tells the other end.
        if let Some((_, Some(task))) = state.current.replace((watch, None)) {
            task.abort();
        }
        true
    }

    /// Stops `watch`, if it is still the one being watched; and if it has not begun yet,
    /// sees that it does not.
    fn end(&self, watch: u64) {
        let mut state = self.lock();
        state.seen = state.seen.max(watch);
        if state.current.as_ref().is_some_and(|(id, _)| *id == watch) {
            if let Some((_, Some(task))) = state.current.take() {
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
    if !watching.begin(watch) {
        return Ok(());
    }
    let started = async {
        let (room, device) = (parse_room(&room)?, parse_device(&device)?);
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
    let mut state = watching.lock();
    // Overtaken while asking: dropping `incoming` tells the other end we are not watching.
    if state.current.as_ref().is_none_or(|(id, _)| *id != watch) {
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
    state.current = Some((watch, Some(task)));
    Ok(())
}

/// Stops watching, if `watch` is still what is being watched.
#[tauri::command]
pub fn stream_unwatch(app: AppHandle, watch: u64) {
    app.state::<Watching>().end(watch);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_out_of_order() {
        let watching = Watching::default();
        // A stop that arrives before its start: the start does nothing.
        watching.end(1);
        assert!(!watching.begin(1));
        // A later start, then an earlier one arriving late: the later stands.
        assert!(watching.begin(3));
        assert!(!watching.begin(2));
        assert_eq!(watching.lock().current.as_ref().map(|(id, _)| *id), Some(3));
        // Stopping an earlier one leaves it alone.
        watching.end(2);
        assert!(watching.lock().current.is_some());
        watching.end(3);
        assert!(watching.lock().current.is_none());
    }
}
