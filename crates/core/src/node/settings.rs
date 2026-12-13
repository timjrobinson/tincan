//! This device's settings, and which chatroom is in front of the person.

use super::*;

impl Node {
    pub fn settings(&self) -> Settings {
        lock(&self.0.settings).clone()
    }

    /// Changes the settings named in `patch`, a JSON object with some of the fields of
    /// `Settings`, and returns them all.
    pub fn set_settings(&self, patch: serde_json::Value) -> Result<Settings> {
        let inner = &self.0;
        let me = inner.person().to_string();
        let (old, new) = {
            let mut current = lock(&inner.settings);
            let mut value = serde_json::to_value(&*current)?;
            let (Some(into), Some(from)) = (value.as_object_mut(), patch.as_object()) else {
                bail!("settings must be an object");
            };
            for (k, v) in from {
                ensure!(into.contains_key(k), "unknown setting: {k}");
                into.insert(k.clone(), v.clone());
            }
            let mut new: Settings = serde_json::from_value(value).context("bad settings")?;
            new.tidy();
            new.ignored.retain(|id| *id != me);
            let old = std::mem::replace(&mut *current, new.clone());
            (old, new)
        };
        lock(&inner.store).kv_set("settings", &serde_json::to_vec(&new)?)?;
        let (ignored, volumes) = settings_index(&new);
        *lock(&inner.ignored) = ignored;
        *lock(&inner.volumes) = volumes;
        let _ = inner.ui.send(UiEvent::Settings {
            settings: new.clone(),
        });
        if old.data_saver != new.data_saver {
            // Allowances were sized for the other mode.
            lock(&inner.image_budget).clear();
        }
        if old.data_saver != new.data_saver || old.ignored != new.ignored {
            let rooms: Vec<_> = lock(&inner.rooms).values().cloned().collect();
            for room in rooms {
                // Someone no longer ignored has things for us to catch up on.
                let heads = inner.have_heads(&room);
                for peer in lock(&room.peers).values() {
                    peer.send(PeerMsg::Have {
                        heads: heads.clone(),
                    });
                }
                room.poke.notify_one();
            }
        }
        if old.image_cache_mb != new.image_cache_mb || old.data_saver != new.data_saver {
            inner.trim_cache();
        }
        Ok(new)
    }

    /// Says which chatroom the person is looking at, if any. With data saver on, that is
    /// the one that stays connected.
    pub fn set_focus(&self, room: Option<&str>) {
        let inner = &self.0;
        let id: Option<RoomId> = room.and_then(|r| r.parse().ok());
        let old = std::mem::replace(&mut *lock(&inner.focus), id);
        if old == id {
            return;
        }
        let rooms = lock(&inner.rooms);
        if let Some(room) = old.and_then(|id| rooms.get(&id)) {
            *lock(&room.awake_until) = Instant::now() + DOZE_LINGER;
        }
        if let Some(room) = id.and_then(|id| rooms.get(&id)) {
            room.poke.notify_one();
        }
    }
}
