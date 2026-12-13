//! Connects the core's voice transport to the sound devices. All of the behaviour is in
//! `tincan_audio::session`: this only passes things along. Packets from peers and where
//! the core says we are go in; microphone packets go out through the node, and the window
//! hears who is talking and what went wrong.

use tincan_audio::{Choice, DeviceList, Devices, Event, Handle, Voice};
use tincan_core::{MyVoiceView, Node, PublicKey, Settings, UiEvent};
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::broadcast::error::RecvError;

use crate::EVENT;

/// The running voice session, kept so that it can be stopped on the way out. What tells
/// two channels apart is the chatroom and the channel in it.
pub struct Session(Handle<PublicKey, (String, u32)>);

/// Closes the microphone and speakers and waits until they are. Called when the app exits.
pub fn stop(app: &AppHandle) {
    if let Some(session) = app.try_state::<Session>() {
        session.0.stop();
    }
}

/// The sound devices the person picked in Settings.
fn choice(settings: &Settings) -> Choice {
    let pick = |id: &String| (!id.is_empty()).then(|| id.clone());
    Choice {
        input: pick(&settings.audio_in),
        output: pick(&settings.audio_out),
    }
}

fn place(voice: Option<MyVoiceView>) -> Option<Voice<(String, u32)>> {
    voice.map(|v| Voice {
        place: (v.room, v.channel),
        muted: v.muted,
    })
}

/// The microphones and outputs to choose from, for Settings.
#[tauri::command]
pub async fn audio_devices() -> Result<serde_json::Value, String> {
    // Asking the system can take a moment.
    let list: DeviceList = tokio::task::spawn_blocking(tincan_audio::devices)
        .await
        .map_err(|err| err.to_string())?;
    let view = |devices: &[tincan_audio::DeviceInfo]| -> Vec<serde_json::Value> {
        devices
            .iter()
            .map(|d| json!({ "id": d.id, "name": d.name }))
            .collect()
    };
    Ok(json!({ "inputs": view(&list.inputs), "outputs": view(&list.outputs) }))
}

pub fn spawn(node: Node, app: AppHandle) {
    let (sender, window) = (node.clone(), app.clone());
    let session = tincan_audio::spawn(
        Devices,
        node.id(),
        choice(&node.settings()),
        move |packet: &[u8]| sender.voice_send(packet),
        move |event| {
            let payload = match event {
                Event::Speaking(ids) => {
                    let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
                    json!({ "type": "speaking", "ids": ids })
                }
                Event::Error(message) => json!({ "type": "audio_error", "message": message }),
            };
            let _ = window.emit(EVENT, payload);
        },
    );
    let session = match session {
        Ok(session) => session,
        Err(err) => {
            tracing::error!("no voice: could not start its thread: {err}");
            return;
        }
    };
    if !app.manage(Session(session)) {
        // Started twice: the first one stands.
        stop(&app);
        return;
    }

    if let Some(mut packets) = node.take_voice_receiver() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(packet) = packets.recv().await {
                // Dropped by the session unless we are in a voice channel.
                let session = app.state::<Session>();
                if let Err(err) = session.0.packet(packet.peer, packet.seq, &packet.data, packet.gain) {
                    tracing::debug!("dropped a voice packet: {err:#}");
                }
            }
        });
    }

    tauri::async_runtime::spawn(async move {
        let mut events = node.subscribe();
        // Whatever happened before we were listening.
        app.state::<Session>().0.voice(place(node.state().voice));
        loop {
            let session = app.state::<Session>();
            match events.recv().await {
                Ok(UiEvent::MyVoice { voice }) => session.0.voice(place(voice)),
                Ok(UiEvent::Settings { settings }) => session.0.devices(choice(&settings)),
                Ok(_) => {}
                // May have missed a change: ask.
                Err(RecvError::Lagged(_)) => {
                    session.0.devices(choice(&node.settings()));
                    session.0.voice(place(node.state().voice));
                }
                Err(RecvError::Closed) => break,
            }
        }
        // The core is gone: so is the call.
        app.state::<Session>().0.voice(None);
    });
}
