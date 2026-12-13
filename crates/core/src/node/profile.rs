//! Who this device belongs to: the name, the password, and telling rooms about both.

use super::*;

impl Node {
    pub fn set_name(&self, name: &str) -> Result<()> {
        let name = name.trim().to_string();
        check_name(&name)?;
        if lock(&self.0.name).as_deref() == Some(name.as_str()) {
            return Ok(());
        }
        ensure!(
            lock(&self.0.rename_limit).try_take(1.0),
            "you have changed your name several times just now. Try again in a minute"
        );
        let ts = now_ms().max(self.0.name_ts.load(Ordering::Relaxed) + 1);
        self.0.adopt_name(name, ts)?;
        self.0.broadcast_profile();
        Ok(())
    }

    pub fn has_password(&self) -> bool {
        lock(&self.0.store).has_password().unwrap_or(false)
    }

    /// Sets, changes or removes the password that this device's keys are stored under and
    /// that Tincan asks for when it starts. `current` has to be right if there is one.
    pub fn set_password(&self, current: Option<&str>, new: Option<&str>) -> Result<()> {
        let mut store = lock(&self.0.store);
        if store.has_password()? {
            store.unlock(current.unwrap_or_default())?;
        }
        store.set_password(new.filter(|p| !p.is_empty()))
    }
}

impl Inner {
    pub(super) fn person(&self) -> PublicKey {
        lock(&self.identity).person
    }

    pub(super) fn profile(&self) -> ProfileView {
        ProfileView {
            id: self.person().to_string(),
            device: self.me.to_string(),
            name: lock(&self.name).clone(),
            devices: lock(&self.known_siblings).len() + 1,
        }
    }

    pub(super) fn require_name(&self) -> Result<String> {
        lock(&self.name)
            .clone()
            .context("set up your profile name first")
    }

    /// Records a new name for this person and makes it known in their rooms.
    pub(super) fn adopt_name(self: &Arc<Self>, name: String, ts: u64) -> Result<()> {
        {
            let store = lock(&self.store);
            store.kv_set("name", name.as_bytes())?;
            store.kv_set("name_ts", &ts.to_le_bytes())?;
        }
        *lock(&self.name) = Some(name);
        self.name_ts.store(ts, Ordering::Relaxed);
        let _ = self.ui.send(UiEvent::Profile { me: self.profile() });
        let rooms: Vec<_> = lock(&self.rooms).values().cloned().collect();
        for room in rooms {
            self.publish_name(&room);
        }
        Ok(())
    }

    /// Posts this device's certificate to a room that only has the owner's word for whose
    /// device it is.
    pub(super) fn publish_cert(self: &Arc<Self>, room: &Arc<Room>) {
        if let Some(cert) = self.owed_cert(room) {
            if let Err(err) = self.append_own(room, EventBody::Cert { cert }) {
                debug!("could not post the device certificate yet: {err:#}");
            }
        }
    }

    /// The certificate this device still has to post in a room, if any.
    pub(super) fn owed_cert(&self, room: &Room) -> Option<DeviceCert> {
        let cert = lock(&self.identity).cert.clone()?;
        let st = lock(&room.state);
        st.member(&self.me)
            .is_some_and(|m| m.active && !m.proven && m.person == cert.person)
            .then_some(cert)
    }

    /// Posts our name to a room that shows a different one for us.
    pub(super) fn publish_name(self: &Arc<Self>, room: &Arc<Room>) {
        let Some(name) = lock(&self.name).clone() else {
            return;
        };
        let person = self.person();
        let ts = {
            let st = lock(&room.state);
            if st.status != Status::Joined || !st.is_active(&self.me) {
                return;
            }
            match st.names.get(&person) {
                Some(current) if current.name == name => return,
                // Later than the rename it replaces, whatever the clocks say.
                Some(current) => now_ms().max(current.stamp.0 + 1),
                None => now_ms(),
            }
        };
        if let Err(err) = self.append_own_at(room, EventBody::Profile { name }, ts) {
            debug!("could not publish new name: {err:#}");
        }
    }
}
