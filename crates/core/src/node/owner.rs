//! What only a chatroom's owner can do, from whichever of the owner's devices.

use super::*;

impl Node {
    pub async fn approve_join(&self, room: &str, requester: &str) -> Result<()> {
        let requester: PublicKey = requester.parse().map_err(|_| anyhow!("bad id"))?;
        self.0.owner_do(room, OwnerCmd::Approve { requester }).await
    }

    pub async fn deny_join(&self, room: &str, requester: &str) -> Result<()> {
        let requester: PublicKey = requester.parse().map_err(|_| anyhow!("bad id"))?;
        self.0.owner_do(room, OwnerCmd::Deny { requester }).await
    }

    /// Lets everyone who was declined ask again.
    pub fn forget_declined(&self, room: &str) -> Result<()> {
        let room = self.0.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can do that");
        {
            let store = lock(&self.0.store);
            store.clear_declined(&room.id)?;
            // For the person's other devices, which keep the list too.
            store.kv_set(
                &format!("declined_cleared:{}", room.id),
                &now_ms().to_le_bytes(),
            )?;
        }
        lock(&room.declined).clear();
        self.0.emit_room(&room);
        self.0.broadcast_profile();
        Ok(())
    }

    /// Whether people who are not members yet may ask to join. Other devices of members
    /// are let in either way.
    pub fn set_accepting(&self, room: &str, accepting: bool) -> Result<()> {
        let room = self.0.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can do that");
        {
            let store = lock(&self.0.store);
            let key = format!("closed:{}", room.id);
            match accepting {
                true => store.kv_delete(&key)?,
                false => store.kv_set(&key, &[1])?,
            }
        }
        room.accepting.store(accepting, Ordering::Relaxed);
        self.0.emit_room(&room);
        self.0.broadcast_profile();
        Ok(())
    }

    /// Replaces the invite code. The old one, and the bare room ID, stop letting anyone ask
    /// to join; requests already waiting stay.
    pub fn reset_invite(&self, room: &str) -> Result<RoomView> {
        let room = self.0.room(room)?;
        ensure!(room.secret.is_some(), "only the owner can change the invite code");
        self.0.set_invite(&room, Some(rand::random()))?;
        self.0.emit_room(&room);
        self.0.broadcast_profile();
        Ok(self.0.room_view(&room))
    }

    /// Removes a person, which means every device of theirs. With `purge`, everything they
    /// wrote in the room is deleted too, for everyone.
    pub async fn remove_member(&self, room: &str, member: &str, purge: bool) -> Result<()> {
        let member: PublicKey = member.parse().map_err(|_| anyhow!("bad id"))?;
        self.0
            .owner_do(room, OwnerCmd::Remove { member, purge })
            .await
    }

    pub async fn create_channel(&self, room: &str, kind: ChannelKind, name: &str) -> Result<()> {
        let name = name.trim().to_string();
        check_name(&name)?;
        self.0.owner_do(room, OwnerCmd::Channel { kind, name }).await
    }
}

impl Inner {
    pub(super) fn set_invite(&self, room: &Room, token: Option<InviteToken>) -> Result<()> {
        let key = format!("invite:{}", room.id);
        match token {
            Some(token) => lock(&self.store).kv_set(&key, &token)?,
            None => lock(&self.store).kv_delete(&key)?,
        }
        *lock(&room.invite) = token;
        Ok(())
    }

    /// Signs someone in with the room key and returns the admission. Owner only.
    pub(super) fn admit(
        self: &Arc<Self>,
        room: &Arc<Room>,
        device: PublicKey,
        person: PublicKey,
        name: String,
    ) -> Result<SignedEvent> {
        let body = if person == device {
            EventBody::Admit {
                member: device,
                name,
            }
        } else {
            EventBody::AdmitDevice {
                device,
                person,
                name,
            }
        };
        self.append_room(room, body)?;
        lock(&room.state)
            .admits
            .get(&device)
            .cloned()
            .context("admission was not recorded")
    }

    /// Carries out an owner's action: here, or by asking another of this person's devices.
    pub(super) async fn owner_do(self: &Arc<Self>, room: &str, cmd: OwnerCmd) -> Result<()> {
        let room = self.room(room)?;
        match self.owner_route(&room)? {
            Route::Here => self.owner_local(&room, cmd),
            Route::Via(device) => self.relay(device, room.id, cmd).await,
        }
    }

    /// Which device signs. Room events are numbered in one sequence, so two devices that
    /// each signed the next one would leave the members with different rooms. Whenever the
    /// owner's devices can reach each other they therefore agree on one: the device the
    /// room was made on, or failing that the smallest ID among those holding the key. A
    /// device signs with its copy of the key only when it can see nobody better placed.
    pub(super) fn owner_route(&self, room: &Room) -> Result<Route> {
        if room.secret.is_some() {
            return Ok(Route::Here);
        }
        let made_on = {
            let st = lock(&room.state);
            st.owner.filter(|owner| st.person_of(owner) == self.person())
        };
        let made_on = made_on.context("only the owner can do that")?;
        let siblings = lock(&self.siblings);
        if siblings.get(&made_on).is_some_and(|s| s.modern) {
            return Ok(Route::Via(made_on));
        }
        let holder = siblings
            .iter()
            .filter(|(_, s)| s.modern && s.keys.contains(&room.id))
            .map(|(id, _)| *id)
            .chain(room.key_copy.get().map(|_| self.me))
            .min();
        match holder {
            Some(id) if id == self.me => Ok(Route::Here),
            Some(id) => Ok(Route::Via(id)),
            None => bail!(
                "this device has not been given the chatroom's key yet. Open Tincan on the \
                 device the chatroom was made on while this one is running"
            ),
        }
    }

    /// Asks another of this person's devices to carry out an owner's action, and waits to
    /// hear how it went.
    pub(super) async fn relay(&self, to: PublicKey, room: RoomId, cmd: OwnerCmd) -> Result<()> {
        let id: u64 = rand::random();
        let (tx, rx) = oneshot::channel();
        lock(&self.relays).insert(id, tx);
        let sent = lock(&self.siblings)
            .get(&to)
            .is_some_and(|s| s.tx.send(LinkMsg::Do { id, room, cmd }).is_ok());
        let answer = match sent {
            true => timeout(RELAY_TIMEOUT, rx).await.ok().and_then(|r| r.ok()),
            false => None,
        };
        lock(&self.relays).remove(&id);
        match answer {
            Some(None) => Ok(()),
            Some(Some(error)) => bail!("{error}"),
            // Not done here instead: it may have been done there.
            None => bail!("your other device did not answer. Try again in a moment"),
        }
    }

    /// Carries out an owner's action on this device, which has to hold the room key.
    pub(super) fn owner_local(self: &Arc<Self>, room: &Arc<Room>, cmd: OwnerCmd) -> Result<()> {
        ensure!(room.signing_key().is_some(), "only the owner can do that");
        match cmd {
            OwnerCmd::Approve { requester } => self.approve_local(room, requester),
            OwnerCmd::Deny { requester } => self.deny_local(room, requester),
            OwnerCmd::Remove { member, purge } => self.remove_local(room, member, purge),
            OwnerCmd::Channel { kind, name } => self.channel_local(room, kind, &name),
            OwnerCmd::Heal { a, b } => self.heal_local(room, a, b),
        }
    }

    pub(super) fn approve_local(self: &Arc<Self>, room: &Arc<Room>, requester: PublicKey) -> Result<()> {
        let requests = {
            let st = lock(&room.state);
            let waiting = room.waiting(&st);
            let req = waiting
                .iter()
                .find(|r| r.requester == requester)
                .context("no such join request")?;
            if st.person_active(&req.person) {
                ensure!(
                    st.devices_of(&req.person).len() < MAX_DEVICES,
                    "they already have {MAX_DEVICES} devices in this chatroom"
                );
            } else {
                ensure!(
                    st.active_people() < MAX_MEMBERS,
                    "this chatroom is full ({MAX_MEMBERS} members)"
                );
            }
            // Saying yes to a person covers any other device of theirs that is waiting.
            let mut requests = vec![req.clone()];
            requests.extend(
                waiting
                    .iter()
                    .filter(|r| r.person == req.person && r.requester != requester)
                    .take(MAX_DEVICES - 1)
                    .cloned(),
            );
            requests
        };
        // They will want to connect to us next.
        *lock(&room.awake_until) = Instant::now() + DOZE_LINGER;
        room.poke.notify_one();
        for req in requests {
            // The request is settled, and whoever is waiting on it told, when the admission
            // takes effect (`settle_admitted`): on this device or on another.
            self.admit(room, req.requester, req.person, req.name)?;
        }
        Ok(())
    }

    /// An admission has taken effect, signed here or by another device of the owner: the
    /// request that led to it is done with.
    pub(super) fn settle_admitted(&self, room: &Room, member: &PublicKey) {
        if self.drop_remote_request(room, member) {
            self.emit_room(room);
        }
        let reply = {
            let st = lock(&room.state);
            if !st.join_requests.iter().any(|r| r.requester == *member) {
                return;
            }
            match st.admits.get(member).cloned() {
                Some(admit) => JoinReply::Approved {
                    admit,
                    owner: self.me,
                    room_name: st.name.clone(),
                },
                None => return,
            }
        };
        if let Err(err) = self.close_request(room, member, reply) {
            warn!("failed to settle a join request: {err:#}");
        }
    }

    /// Forgets what another device said of a request that has now been answered. True if
    /// there was something to forget.
    pub(super) fn drop_remote_request(&self, room: &Room, requester: &PublicKey) -> bool {
        let mut changed = false;
        for list in lock(&room.remote_requests).values_mut() {
            let before = list.len();
            list.retain(|r| r.requester != *requester);
            changed |= list.len() != before;
        }
        changed
    }

    pub(super) fn deny_local(&self, room: &Room, requester: PublicKey) -> Result<()> {
        // Remembered, so that asking again and again does not reach the owner again and
        // again; and by all the owner's devices, whichever of them is asked.
        let person = {
            let st = lock(&room.state);
            let waiting = room.waiting(&st);
            waiting
                .iter()
                .find(|r| r.requester == requester)
                .map(|r| r.person)
        };
        for who in [Some(requester), person].into_iter().flatten() {
            lock(&self.store).add_declined(&room.id, &who, now_ms())?;
            lock(&room.declined).insert(who);
        }
        self.drop_remote_request(room, &requester);
        self.close_request(room, &requester, JoinReply::Denied)
    }

    pub(super) fn remove_local(
        self: &Arc<Self>,
        room: &Arc<Room>,
        person: PublicKey,
        purge: bool,
    ) -> Result<()> {
        ensure!(person != self.person(), "you cannot remove yourself");
        let devices = lock(&room.state).devices_of(&person);
        ensure!(!devices.is_empty(), "not a member");
        for member in devices {
            // `upto` is where their log is cut: at what we have seen of it, or at the start.
            let upto = match purge {
                true => 0,
                false => lock(&room.state).head(&member),
            };
            self.append_room(room, EventBody::Remove { member, upto })?;
        }
        Ok(())
    }

    pub(super) fn channel_local(
        self: &Arc<Self>,
        room: &Arc<Room>,
        kind: ChannelKind,
        name: &str,
    ) -> Result<()> {
        let name = name.trim().to_string();
        check_name(&name)?;
        let id = loop {
            let id: ChannelId = rand::random();
            if !lock(&room.state).channels.iter().any(|c| c.id == id) {
                break id;
            }
        };
        self.append_room(room, EventBody::Channel { id, kind, name })
    }
}
