//! Connects the core's voice transport to the sound devices: packets from peers go into the
//! mixer, microphone packets go out through the node, and the window hears who is talking.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use tincan_audio::{Engine, Mixer};
use tincan_core::{Node, PublicKey, UiEvent};
use serde_json::json;
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast::error::RecvError;

use crate::EVENT;

pub fn spawn(node: Node, app: AppHandle) {
    let mixer: Arc<Mutex<Mixer<PublicKey>>> = Arc::default();

    if let Some(mut packets) = node.take_voice_receiver() {
        let mixer = mixer.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(packet) = packets.recv().await {
                let mut mixer = mixer.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(err) = mixer.push(packet.peer, packet.seq, &packet.data) {
                    tracing::debug!("dropped a voice packet: {err:#}");
                }
                // The volume the person chose for this speaker.
                mixer.set_gain(packet.peer, packet.gain);
            }
        });
    }

    tauri::async_runtime::spawn(async move {
        let mut events = node.subscribe();
        let mut engine: Option<Engine> = None;
        let mut muted = false;
        let mut speaking: Vec<String> = Vec::new();
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        let me = node.id().to_string();
        loop {
            tokio::select! {
                event = events.recv() => {
                    let voice = match event {
                        Ok(UiEvent::MyVoice { voice }) => voice,
                        Ok(_) => continue,
                        // May have missed a change: ask.
                        Err(RecvError::Lagged(_)) => node.state().voice,
                        Err(RecvError::Closed) => break,
                    };
                    muted = voice.as_ref().is_some_and(|v| v.muted);
                    match (voice.is_some(), engine.is_some()) {
                        (true, false) => {
                            let (sender, errors) = (node.clone(), app.clone());
                            engine = Some(Engine::start(
                                mixer.clone(),
                                move |packet| sender.voice_send(packet),
                                move |message| {
                                    let _ = errors.emit(EVENT, json!({ "type": "audio_error", "message": message }));
                                },
                            ));
                        }
                        (false, true) => {
                            // Stopping waits for the audio thread, which can take a moment.
                            let stopping = engine.take();
                            let _ = tokio::task::spawn_blocking(move || drop(stopping)).await;
                            mixer.lock().unwrap_or_else(|e| e.into_inner()).clear();
                        }
                        _ => {}
                    }
                }
                _ = tick.tick() => {
                    let mut now: Vec<String> = match &engine {
                        Some(engine) => {
                            let mut ids: Vec<String> = mixer
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .speaking()
                                .iter()
                                .map(|id| id.to_string())
                                .collect();
                            if engine.speaking() && !muted {
                                ids.push(me.clone());
                            }
                            ids
                        }
                        None => Vec::new(),
                    };
                    now.sort();
                    if now != speaking {
                        speaking = now;
                        let _ = app.emit(EVENT, json!({ "type": "speaking", "ids": speaking }));
                    }
                }
            }
        }
    });
}
