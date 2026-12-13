//! Showing this computer's screen to the voice channel: starts and stops the capture, feeds
//! what it encodes to the core, and tells the window when a game is in full screen.
//!
//! Starting takes a while (the screens are listed, a thread is started) and the person
//! can leave the channel, stop, or start again meanwhile. So every start and stop takes
//! a number (`Live::turn`), and a start only announces if its number is still the latest
//! and we are still in the voice channel it was asked in. Announcing and putting the
//! stream in place happen under one lock, as does everything else that looks at either,
//! so nobody sees one without the other.
//!
//! Everything the core is asked about the stream is in `announce`, `feed` and
//! `withdraw`, next to each other below.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use std::sync::atomic::AtomicU64;
use tauri::{AppHandle, Emitter, Manager};

use tincan_core::{ApiError, ChannelId, Node, UiEvent, VideoFrame};
use tincan_video::{Detector, Game, Options, Stream};

use crate::EVENT;

/// How often the window in front is looked at, while in a voice channel.
const LOOK_EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Showing {
    live: Mutex<Live>,
    game: Mutex<Option<Game>>,
    in_voice: AtomicBool,
    /// The program is closing: the thread looking for games stops.
    quit: AtomicBool,
    games: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct Live {
    /// Goes up with every start and every stop: whoever holds an older number has been
    /// overtaken and does nothing more.
    turn: u64,
    /// Never dropped while `live` is locked: dropping waits for the stream's thread,
    /// which may itself be waiting for the lock to say it failed.
    stream: Option<Stream>,
    /// The core's number for what we announced, which frames and the stop must name. It
    /// is shared with the stream's thread; 0 until announced.
    session: Arc<AtomicU64>,
}

impl Showing {
    /// Stops what is being shown and the looking for games, and waits for both threads.
    /// For when the program closes.
    pub fn shutdown(&self) {
        self.quit.store(true, Ordering::Relaxed);
        let old = {
            let mut live = lock(&self.live);
            live.turn += 1;
            live.stream.take()
        };
        drop(old);
        if let Some(games) = lock(&self.games).take() {
            games.thread().unpark();
            let _ = games.join();
        }
    }
}

// What the core is asked about our stream: all of it, here.

/// Tells the voice channel we are showing, under `title`. Returns the core's number for
/// this showing: frames and the stop name it, so those of an earlier one do nothing.
fn announce(node: &Node, title: &str) -> Result<u64, ApiError> {
    Ok(node.stream_start(title)?)
}

/// One encoded picture for whoever is watching.
fn feed(node: &Node, session: u64, key: bool, ts: u64, data: &[u8]) {
    node.stream_send(
        session,
        VideoFrame {
            key,
            ts,
            data: bytes::Bytes::copy_from_slice(data),
        },
    )
}

/// Tells the voice channel we no longer are showing what `session` announced.
fn withdraw(node: &Node, session: u64) {
    if session != 0 {
        node.stream_stop(Some(session))
    }
}

/// The voice channel we are in.
fn place(node: &Node) -> Option<(String, ChannelId)> {
    node.state().voice.map(|voice| (voice.room, voice.channel))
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
        // What is encoding our stream, in words, while someone watches it.
        "encoding": lock(&app.state::<Arc<Showing>>().live).stream.as_ref().and_then(|s| s.encoding()),
    })
}

/// Starts showing a screen (the primary one unless `source` says which) to the voice
/// channel we are in, under `title`.
#[tauri::command]
pub async fn stream_start(
    app: AppHandle,
    source: Option<String>,
    title: Option<String>,
) -> Result<(), ApiError> {
    const OVERTAKEN: &str = "showing the screen was called off";
    let node = crate::node(&app).ok_or_else(crate::locked)?;
    let showing = app.state::<Arc<Showing>>().inner().clone();
    let title = title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or("Screen")
        .to_string();
    let Some(at) = place(&node) else {
        return Err(crate::failure("join a voice channel first"));
    };
    let turn = {
        let mut live = lock(&showing.live);
        live.turn += 1;
        live.turn
    };
    // Still the latest, and still where the person was when they asked?
    let still = |live: &Live| live.turn == turn && place(&node).as_ref() == Some(&at);

    let source = match source {
        Some(source) => source,
        None => tokio::task::spawn_blocking(tincan_video::sources)
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|s| s.primary)
            .map(|s| s.id)
            .ok_or_else(|| crate::failure("there is no screen to show"))?,
    };
    if !still(&lock(&showing.live)) {
        return Err(crate::failure(OVERTAKEN));
    }
    let settings = node.settings();
    let (feeder, failing, errors) = (node.clone(), (node.clone(), showing.clone()), app.clone());
    // Filled in once announced. Until then there is nobody to send a picture to.
    let session = Arc::new(AtomicU64::new(0));
    let (feeding, failed) = (session.clone(), session.clone());
    // Set if the stream gives up, which it can do before it has been announced.
    let died = Arc::new(AtomicBool::new(false));
    let dying = died.clone();
    // Not announced yet: with nobody watching the thread only waits.
    let stream = Stream::start(
        Options {
            source,
            // 0 leaves it to the stream, which goes by what ends up encoding.
            max_height: Some(settings.stream_height).filter(|lines| *lines > 0),
            fps: settings.stream_fps,
        },
        move |key, ts, data| feed(&feeder, feeding.load(Ordering::Relaxed), key, ts, data),
        move |message| {
            let (node, showing) = failing;
            let live = lock(&showing.live);
            dying.store(true, Ordering::Relaxed);
            // Only if this is the stream being shown: a later one is not ours to stop,
            // and one not announced yet has nothing to take back. (Not by `turn`: a
            // later start that came to nothing leaves this one showing.)
            if !Arc::ptr_eq(&live.session, &failed) {
                return;
            }
            withdraw(&node, failed.swap(0, Ordering::Relaxed));
            drop(live);
            let _ = errors.emit(EVENT, json!({ "type": "stream_error", "message": message }));
        },
    )
    .map_err(crate::failure)?;

    let (old, result) = {
        let mut live = lock(&showing.live);
        if !still(&live) {
            (Some(stream), Err(crate::failure(OVERTAKEN)))
        } else if died.load(Ordering::Relaxed) {
            // It has said why already (`stream_error`).
            (
                Some(stream),
                Err(crate::failure("the screen could not be shown")),
            )
        } else {
            match announce(&node, &title) {
                Ok(number) => {
                    session.store(number, Ordering::Relaxed);
                    live.session = session;
                    // Someone may already have asked to watch.
                    let demand = *node.stream_demand().borrow();
                    stream.set_key(demand.key);
                    stream.set_viewers(demand.viewers);
                    (live.stream.replace(stream), Ok(()))
                }
                Err(err) => (Some(stream), Err(err)),
            }
        }
    };
    // Stopping waits for the capture thread to finish its frame.
    let _ = tokio::task::spawn_blocking(move || drop(old)).await;
    result
}

#[tauri::command]
pub async fn stream_stop(app: AppHandle) {
    let showing = app.state::<Arc<Showing>>().inner().clone();
    let old = {
        let mut live = lock(&showing.live);
        live.turn += 1;
        if let Some(node) = crate::node(&app) {
            withdraw(&node, live.session.swap(0, Ordering::Relaxed));
        }
        live.stream.take()
    };
    let _ = tokio::task::spawn_blocking(move || drop(old)).await;
}

pub fn spawn(node: Node, app: AppHandle) {
    let showing = app.state::<Arc<Showing>>().inner().clone();
    showing
        .in_voice
        .store(node.state().voice.is_some(), Ordering::Relaxed);
    // A graphics card's encoder that took the program down when it was tried is
    // remembered here, and left alone until the next version.
    tincan_video::encode::keep_verdicts(
        app.state::<crate::DataDir>().0.clone(),
        &app.package_info().version.to_string(),
    );

    // The capture only runs while someone watches, and makes a key frame when one is needed.
    {
        let (showing, mut demand) = (showing.clone(), node.stream_demand());
        tauri::async_runtime::spawn(async move {
            while demand.changed().await.is_ok() {
                let live = lock(&showing.live);
                let now = *demand.borrow_and_update();
                if let Some(stream) = live.stream.as_ref() {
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
            // `Resync` is what a listener that fell behind is given: it may have missed one.
            while let Some(event) = tincan_core::next_event(&mut events).await {
                if !matches!(event, UiEvent::MyVoice { .. } | UiEvent::Resync) {
                    continue;
                }
                // The event says how things were when it was sent, which may be before
                // a stream started since: go by how they are, under the lock a start
                // announces under.
                let old = {
                    let mut live = lock(&showing.live);
                    let voice = node.state().voice;
                    showing.in_voice.store(voice.is_some(), Ordering::Relaxed);
                    if voice.is_none_or(|v| v.stream.is_none()) {
                        live.stream.take()
                    } else {
                        None
                    }
                };
                if old.is_some() {
                    let _ = tokio::task::spawn_blocking(move || drop(old)).await;
                }
            }
        });
    }

    // Looking for a game in full screen, only while there is a channel to show it to.
    if tincan_video::supported() {
        let looking = showing.clone();
        let games = std::thread::Builder::new()
            .name("tincan-games".into())
            .spawn(move || {
                let showing = looking;
                let mut detector: Option<Detector> = None;
                loop {
                    // Parked, not asleep, so that closing the program does not wait for it.
                    let until = Instant::now() + LOOK_EVERY;
                    while !showing.quit.load(Ordering::Relaxed) {
                        match until.checked_duration_since(Instant::now()) {
                            Some(left) if !left.is_zero() => std::thread::park_timeout(left),
                            _ => break,
                        }
                    }
                    if showing.quit.load(Ordering::Relaxed) {
                        return;
                    }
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
                        let _ =
                            app.emit(EVENT, json!({ "type": "game", "game": game_view(&game) }));
                    }
                }
            });
        match games {
            Ok(games) => *lock(&showing.games) = Some(games),
            Err(err) => tracing::warn!("could not start looking for games: {err}"),
        }
    }
}
