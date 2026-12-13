//! This device's settings, and which chatroom is in front of the person.

use super::*;

impl Node {
    pub fn settings(&self) -> Settings {
        lock(&self.0.settings).clone()
    }

    /// Changes the settings named in `patch`, a JSON object with some of the fields of
    /// `Settings`, and returns them all.
    ///
    /// The lists in there (who is ignored, which chatrooms are muted, the volumes) are
    /// replaced whole. To change one entry use `set_ignored`, `set_room_muted` or
    /// `set_volume`: two of those at once cannot undo each other.
    pub fn set_settings(&self, patch: serde_json::Value) -> Result<Settings> {
        let serde_json::Value::Object(patch) = patch else {
            bail!("settings must be an object");
        };
        self.0.change_settings(|mut settings| {
            for (field, value) in patch {
                // Not for the interface to set: it says which copy is the newer.
                if field == "rev" {
                    continue;
                }
                settings = settings
                    .with(&field, value)
                    .map_err(|err| anyhow!("bad settings: {err}"))?;
            }
            Ok(settings)
        })
    }

    /// How loud one person is for us, in percent. 100 is as they come.
    pub fn set_volume(&self, person: &PersonId, volume: u32) -> Result<Settings> {
        self.0.change_settings(|mut settings| {
            match volume {
                100 => settings.volumes.remove(&person.to_string()),
                _ => settings.volumes.insert(person.to_string(), volume),
            };
            Ok(settings)
        })
    }

    pub fn set_ignored(&self, person: &PersonId, ignored: bool) -> Result<Settings> {
        ensure!(
            !ignored || *person != self.0.person(),
            "you cannot ignore yourself"
        );
        self.0.change_settings(|mut settings| {
            listed(&mut settings.ignored, person, ignored);
            Ok(settings)
        })
    }

    pub fn set_room_muted(&self, room: &RoomId, muted: bool) -> Result<Settings> {
        self.0.change_settings(|mut settings| {
            listed(&mut settings.muted_rooms, room, muted);
            Ok(settings)
        })
    }

    /// Says which chatroom the person is looking at, if any. With data saver on, that is
    /// the one that stays connected.
    pub fn set_focus(&self, room: Option<RoomId>) {
        let inner = &self.0;
        let old = std::mem::replace(&mut *lock(&inner.focus), room);
        if old == room {
            return;
        }
        let rooms = lock(&inner.rooms);
        if let Some(room) = old.and_then(|id| rooms.get(&id)) {
            *lock(&room.awake_until) = Instant::now() + DOZE_LINGER;
        }
        if let Some(room) = room.and_then(|id| rooms.get(&id)) {
            room.poke.notify_one();
        }
    }
}

/// Puts `id` in a list of IDs, or takes it out.
fn listed(list: &mut Vec<String>, id: &impl std::fmt::Display, present: bool) {
    let id = id.to_string();
    list.retain(|other| *other != id);
    if present {
        list.push(id);
    }
}

impl Inner {
    /// Changes the settings: `change` is handed the current ones and returns the new.
    /// One change at a time, stored before it takes effect, so that what is in force is
    /// never ahead of what a restart would bring back.
    pub(super) fn change_settings(
        self: &Arc<Self>,
        change: impl FnOnce(Settings) -> Result<Settings>,
    ) -> Result<Settings> {
        let _one_at_a_time = lock(&self.settings_write);
        let old = lock(&self.settings).clone();
        let mut new = change(old.clone())?;
        new.tidy();
        let me = self.person().to_string();
        new.ignored.retain(|id| *id != me);
        new.rev = old.rev;
        if new == old {
            return Ok(old);
        }
        new.rev = old.rev.saturating_add(1);
        lock(&self.store).kv_set(keys::SETTINGS, &serde_json::to_vec(&new)?)?;
        let (ignored, volumes) = settings_index(&new);
        *lock(&self.settings) = new.clone();
        *lock(&self.ignored) = ignored;
        *lock(&self.volumes) = volumes;
        self.emit(UiEvent::Settings {
            settings: new.clone(),
        });
        if old.data_saver != new.data_saver {
            // Allowances were sized for the other mode.
            lock(&self.image_budget).clear();
        }
        let policy = new.policy();
        let rooms: Vec<_> = lock(&self.rooms).values().cloned().collect();
        for room in &rooms {
            // What members may have from us changes for the connections that are open too.
            room.reshape_budgets(&policy);
        }
        if old.data_saver != new.data_saver || old.ignored != new.ignored {
            for room in &rooms {
                // Someone no longer ignored has things for us to catch up on.
                self.send_have(room);
                room.poke.notify_one();
            }
        }
        if old.image_cache_mb != new.image_cache_mb || old.data_saver != new.data_saver {
            self.trim_cache();
        }
        Ok(new)
    }
}
