//! Showing this computer's screen to the voice channel: starts and stops the capture, feeds
//! what it encodes to the core, and tells the window when a game is in full screen.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tincan_core::{Node, UiEvent, VideoFrame};
use tincan_video::{Detector, Game, Options, Stream};
use tokio::sync::broadcast::error::RecvError;

use crate::EVENT;

/// How often the window in front is looked at, while in a voice channel.
const LOOK_EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Showing {
    stream: Mutex<Option<Stream>>,
    game: Mutex<Option<Game>>,
    in_voice: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn game_view(game: &Option<Game>) -> Value {
    match game {
        Some(game) => json!({ "title": game.title, "source": game.source }),
        None => Value::Null,
    }
}

/// Whether this computer can show its screen, the screens there are, and the game in full
/// screen if one has been noticed.
#[tauri::command]
pub async fn stream_info(app: AppHandle) -> Value {
    let sources = tokio::task::spawn_blocking(tincan_video::sources)
        .await
        .unwrap_or_default();
    let sources: Vec<Value> = sources
        .iter()
        .map(|s| {
            json!({
                "id": s.id, "name": s.name, "width": s.width, "height": s.height, "primary": s.primary,
            })
        })
        .collect();
    json!({
        "supported": tincan_video::supported() && !sources.is_empty(),
        "sources": sources,
        "game": game_view(&lock(&app.state::<Arc<Showing>>().game)),
    })
}

/// Starts showing a screen (the primary one unless `source` says which) to the voice
/// channel we are in, under `title`.
#[tauri::command]
pub async fn stream_start(app: AppHandle, source: Option<String>, title: Option<String>) -> Result<(), String> {
    let node = app.try_state::<Node>().ok_or("Tincan is locked")?;
    let node: Node = (*node).clone();
    let showing = app.state::<Arc<Showing>>().inner().clone();
    let source = match source {
        Some(source) => source,
        None => tokio::task::spawn_blocking(tincan_video::sources)
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|s| s.primary)
            .map(|s| s.id)
            .ok_or("there is no screen to show")?,
    };
    let settings = node.settings();
    let max_height = match settings.stream_height {
        // Left to us: the screen as it is where the graphics card encodes, which costs
        // the processor little at any size; otherwise what software keeps up with.
        0 => match tokio::task::spawn_blocking(tincan_video::codec::hardware).await {
            Ok(true) => 2160,
            _ => 1440,
        },
        height => height,
    };
    node.stream_start(title.as_deref().unwrap_or("Screen"))
        .map_err(|err| format!("{err:#}"))?;
    let (sender, stopper, errors) = (node.clone(), node.clone(), app.clone());
    let stream = Stream::start(
        Options {
            source,
            max_height,
            fps: settings.stream_fps,
        },
        move |key, ts, data| {
            sender.stream_send(VideoFrame {
                key,
                ts,
                data: bytes::Bytes::copy_from_slice(data),
            })
        },
        move |message| {
            stopper.stream_stop();
            let _ = errors.emit(EVENT, json!({ "type": "stream_error", "message": message }));
        },
    );
    // Someone may have asked to watch between the two.
    let demand = *node.stream_demand().borrow();
    stream.set_key(demand.key);
    stream.set_viewers(demand.viewers);
    let old = lock(&showing.stream).replace(stream);
    // Stopping waits for the capture thread to finish its frame.
    let _ = tokio::task::spawn_blocking(move || drop(old)).await;
    Ok(())
}

#[tauri::command]
pub async fn stream_stop(app: AppHandle) {
    if let Some(node) = app.try_state::<Node>() {
        node.stream_stop();
    }
    let old = lock(&app.state::<Arc<Showing>>().stream).take();
    let _ = tokio::task::spawn_blocking(move || drop(old)).await;
}

pub fn spawn(node: Node, app: AppHandle) {
    let showing = app.state::<Arc<Showing>>().inner().clone();
    showing.in_voice.store(node.state().voice.is_some(), Ordering::Relaxed);

    // The capture only runs while someone watches, and makes a key frame when one is needed.
    {
        let (showing, mut demand) = (showing.clone(), node.stream_demand());
        tauri::async_runtime::spawn(async move {
            while demand.changed().await.is_ok() {
                let now = *demand.borrow_and_update();
                if let Some(stream) = lock(&showing.stream).as_ref() {
                    stream.set_key(now.key);
                    stream.set_viewers(now.viewers);
                }
            }
        });
    }

    // Leaving the voice channel, by any road, ends what was being shown.
    {
        let (showing, node) = (showing.clone(), node.clone());
        tauri::async_runtime::spawn(async move {
            let mut events = node.subscribe();
            loop {
                let voice = match events.recv().await {
                    Ok(UiEvent::MyVoice { voice }) => voice,
                    Ok(_) => continue,
                    Err(RecvError::Lagged(_)) => node.state().voice,
                    Err(RecvError::Closed) => break,
                };
                showing.in_voice.store(voice.is_some(), Ordering::Relaxed);
                if voice.is_none_or(|v| v.stream.is_none()) {
                    let old = lock(&showing.stream).take();
                    if old.is_some() {
                        let _ = tokio::task::spawn_blocking(move || drop(old)).await;
                    }
                }
            }
        });
    }

    // Looking for a game in full screen, only while there is a channel to show it to.
    if tincan_video::supported() {
        let _ = std::thread::Builder::new().name("tincan-games".into()).spawn(move || {
            let mut detector: Option<Detector> = None;
            loop {
                std::thread::sleep(LOOK_EVERY);
                let found = if showing.in_voice.load(Ordering::Relaxed) {
                    if detector.is_none() {
                        detector = Detector::new().ok();
                    }
                    detector.as_mut().and_then(|d| d.poll())
                } else {
                    detector = None;
                    None
                };
                let mut game = lock(&showing.game);
                if *game != found {
                    *game = found;
                    let _ = app.emit(EVENT, json!({ "type": "game", "game": game_view(&game) }));
                }
            }
        });
    }
}
