//! A room on this device: making, joining, loading, leaving, and its view for the interface.

use super::*;

impl Node {
    pub async fn create_room(&self, name: &str) -> Result<RoomView> {
        let inner = &self.0;
        let name = name.trim().to_string();
        check_name(&name)?;
        let my_name = inner.require_name()?;
        let secret = SecretKey::generate();
        let id = secret.public();
        let row = RoomRow {
            id,
            secret: Some(secret.to_bytes()),
            name: name.clone(),
            status: Status::Joined.as_str().into(),
            owner: Some(inner.me),
            my_admit: None,
        };
        {
            let store = lock(&inner.store);
            store.put_room(&row, now_ms())?;
            store.put_profile_room(&id, true, now_ms())?;
        }
        let room = inner.load_room(row).await?;
        for body in [
            EventBody::RoomMeta {
                name,
                owner: inner.me,
            },
            EventBody::Channel {
                id: rand::random(),
                kind: ChannelKind::Text,
                name: "general".into(),
            },
            EventBody::Channel {
                id: rand::random(),
                kind: ChannelKind::Voice,
                name: "General".into(),
            },
            EventBody::Admit {
                member: inner.me,
                name: my_name,
            },
        ] {
            inner.append_room(&room, body)?;
        }
        inner.broadcast_profile();
        Ok(inner.room_view(&room))
    }

    /// Asks to join the room whose invite code (its public key) is `code`.
    pub async fn join_room(&self, code: &str) -> Result<RoomView> {
        let inner = &self.0;
        inner.require_name()?;
        // The room's ID, and after it the part of the code its owner can replace, if any.
        let code = code.trim().to_ascii_lowercase();
        let parsed = (code.is_ascii() && matches!(code.len(), 64 | 80))
            .then(|| {
                let id = code[..64].parse::<RoomId>().ok()?;
                let token = match code.len() {
                    64 => None,
                    _ => Some(from_hex::<8>(&code[64..])?),
                };
                Some((id, token))
            })
            .flatten();
        let (id, token) = parsed.context("that is not a valid invite code")?;
        ensure!(id != inner.me, "that is your own ID, not a chatroom invite");
        let existing = lock(&inner.rooms).get(&id).cloned();
        if let Some(room) = existing {
            let status = lock(&room.state).status;
            match status {
                Status::Joined => bail!("you are already in this chatroom"),
                Status::Pending => {
                    // Perhaps with a newer code than the one that got no answer.
                    if token.is_some() {
                        inner.set_invite(&room, token)?;
                    }
                    return Ok(inner.room_view(&room));
                }
                // Start over with a clean slate and ask again.
                Status::Denied | Status::Removed => inner.forget_room(&id).await?,
            }
        }
        lock(&inner.store).put_profile_room(&id, true, now_ms())?;
        if let Some(token) = token {
            lock(&inner.store).kv_set(&format!("invite:{id}"), &token)?;
        }
        let room = inner.start_join(id).await?;
        inner.broadcast_profile();
        Ok(inner.room_view(&room))
    }

    /// Forgets a room, here and on this person's other devices. If we own it, nobody new can
    /// join afterwards.
    pub async fn leave_room(&self, room: &str) -> Result<()> {
        let id: RoomId = room.parse().map_err(|_| anyhow!("bad room id"))?;
        lock(&self.0.store).put_profile_room(&id, false, now_ms())?;
        self.0.forget_room(&id).await?;
        self.0.broadcast_profile();
        Ok(())
    }
}

impl Inner {
    pub(super) fn room(&self, id: &str) -> Result<Arc<Room>> {
        let id: RoomId = id.parse().map_err(|_| anyhow!("bad room id"))?;
        lock(&self.rooms)
            .get(&id)
            .cloned()
            .context("no such chatroom")
    }

    pub(super) fn room_view(&self, room: &Room) -> RoomView {
        let person = self.person();
        let (online, mut in_voice): (HashSet<PublicKey>, Vec<_>) = {
            let peers = lock(&room.peers);
            (
                peers.keys().copied().collect(),
                peers
                    .iter()
                    .filter_map(|(id, p)| {
                        p.voice.map(|channel| (*id, channel, p.muted, p.stream.clone()))
                    })
                    .collect(),
            )
        };
        {
            let v = lock(&self.voice);
            if let Some((_, channel)) = v.at.filter(|(r, _)| *r == room.id) {
                in_voice.push((self.me, channel, v.muted, v.stream.clone()));
            }
        }
        // And those we only hear about through others, in a room too big for a full mesh.
        for (id, seen) in lock(&room.voice_seen).iter() {
            if let Some(channel) = seen.live() {
                if *id != self.me && !online.contains(id) {
                    in_voice.push((*id, channel, seen.muted, None));
                }
            }
        }
        in_voice.sort();
        let invite = match *lock(&room.invite) {
            Some(token) => format!("{}{}", room.id, to_hex(&token)),
            None => room.id.to_string(),
        };
        let declined = lock(&room.declined).len();
        let st = lock(&room.state);
        let joined = st.status == Status::Joined;
        // One entry per person, however many devices they have.
        let mut members: Vec<(PublicKey, MemberView)> = Vec::new();
        for (id, m) in &st.members {
            let online = joined && m.active && (*id == self.me || online.contains(id));
            let is_owner = st.owner == Some(*id);
            match members.iter_mut().find(|(p, _)| *p == m.person) {
                Some((_, view)) => {
                    view.active |= m.active;
                    view.online |= online;
                    view.is_owner |= is_owner;
                    view.devices += m.active as usize;
                }
                None => {
                    let name = st.names.get(&m.person);
                    members.push((
                        m.person,
                        MemberView {
                            id: m.person.to_string(),
                            name: name.map_or("?", |n| n.name.as_str()).to_string(),
                            active: m.active,
                            online,
                            is_owner,
                            devices: m.active as usize,
                            was: name.and_then(|n| n.previous.clone()),
                            renamed_at: name.map_or(0, |n| n.stamp.0),
                        },
                    ))
                }
            }
        }
        RoomView {
            id: room.id.to_string(),
            invite,
            accepting: room.accepting.load(Ordering::Relaxed),
            declined,
            name: st.name.clone(),
            status: st.status.as_str().into(),
            is_owner: room.secret.is_some(),
            mine: room.secret.is_some()
                || st.owner.is_some_and(|owner| st.person_of(&owner) == person),
            channels: st.channels.clone(),
            members: members.into_iter().map(|(_, view)| view).collect(),
            join_requests: room
                .waiting(&st)
                .into_iter()
                .map(|r| JoinRequestView {
                    id: r.requester.to_string(),
                    person: r.person.to_string(),
                    name: r.name,
                    ts: r.ts,
                })
                .collect(),
            voice: in_voice
                .into_iter()
                .filter(|(id, ..)| joined && (*id == self.me || st.is_active(id)))
                .map(|(id, channel, muted, stream)| VoiceParticipant {
                    id: id.to_string(),
                    member: st.person_of(&id).to_string(),
                    channel,
                    muted,
                    stream,
                })
                .collect(),
        }
    }

    pub(super) fn emit_room(&self, room: &Room) {
        let _ = self.ui.send(UiEvent::Room {
            room: self.room_view(room),
        });
    }

    pub(super) fn persist_room(&self, room: &Room) -> Result<()> {
        let row = {
            let st = lock(&room.state);
            RoomRow {
                id: room.id,
                secret: room.secret.as_ref().map(|s| s.to_bytes()),
                name: st.name.clone(),
                status: st.status.as_str().into(),
                owner: st.owner,
                my_admit: st.admits.get(&self.me).cloned(),
            }
        };
        lock(&self.store).put_room(&row, now_ms())
    }

    /// Rebuilds a room from disk and starts whatever it needs: the join endpoint if we own
    /// it, the dial loop if we are a member, the join loop if we are still waiting.
    pub(super) async fn load_room(self: &Arc<Self>, row: RoomRow) -> Result<Arc<Room>> {
        let mut st = RoomState::new(Status::parse(&row.status), row.name.clone(), row.owner);
        {
            let store = lock(&self.store);
            for ev in store.all_events(&row.id)? {
                if let Ok(event) = postcard::from_bytes::<Event>(&ev.payload) {
                    st.reduce(&ev, &event, u64::MAX);
                }
            }
            st.join_requests = store.join_requests(&row.id)?;
            // Ones nobody answered in a week are let go.
            let cutoff = now_ms().saturating_sub(JOIN_REQUEST_TTL);
            for stale in st.join_requests.iter().filter(|r| r.ts < cutoff) {
                store.delete_join_request(&row.id, &stale.requester)?;
            }
            st.join_requests.retain(|r| r.ts >= cutoff);
        }
        let (invite, closed, declined, key_copy, heals) = {
            let store = lock(&self.store);
            (
                store
                    .kv_get(&format!("invite:{}", row.id))?
                    .and_then(|b| InviteToken::try_from(b).ok()),
                store.kv_get(&format!("closed:{}", row.id))?.is_some(),
                store.declined(&row.id)?,
                store
                    .secret_get(&format!("roomkey:{}", row.id))?
                    .map(|b| SecretKey::from_bytes(&b))
                    .filter(|key| key.public() == row.id && row.secret.is_none()),
                store
                    .kv_get(&format!("heal:{}", row.id))?
                    .and_then(|b| postcard::from_bytes(&b).ok())
                    .unwrap_or_default(),
            )
        };
        // The log may not have caught up with these yet.
        st.name = row.name.clone();
        if st.owner.is_none() {
            st.owner = row.owner;
        }
        if let Some(admit) = row.my_admit {
            st.admits.entry(self.me).or_insert(admit);
        }
        let status = st.status;
        let room = Arc::new(Room {
            id: row.id,
            secret: row.secret.map(|s| SecretKey::from_bytes(&s)),
            key_copy: key_copy.map(OnceLock::from).unwrap_or_default(),
            remote_requests: Mutex::new(HashMap::new()),
            stood_in: AtomicBool::new(false),
            conflicts_seen: Mutex::new(HashSet::new()),
            heals: Mutex::new(heals),
            healing: Mutex::new(()),
            digest: Mutex::new(None),
            log_sent: Mutex::new(HashMap::new()),
            state: Mutex::new(st),
            peers: Mutex::new(HashMap::new()),
            dialing: Mutex::new(HashSet::new()),
            dial_backoff: Mutex::new(HashMap::new()),
            waiters: Mutex::new(HashMap::new()),
            tasks: Mutex::new(Vec::new()),
            router: Mutex::new(None),
            poke: Notify::new(),
            blob_poke: Notify::new(),
            append: Mutex::new(()),
            voice_seen: Mutex::new(HashMap::new()),
            awake_until: Mutex::new(Instant::now()),
            last_awake: Mutex::new(None),
            invite: Mutex::new(invite),
            accepting: AtomicBool::new(!closed),
            declined: Mutex::new(declined.into_iter().collect()),
        });
        lock(&self.rooms).insert(room.id, room.clone());
        // A room is one of the places a device finds the person's other devices.
        let person = self.person();
        for device in lock(&room.state).devices_of(&person) {
            self.hint_sibling(device);
        }

        if room.secret.is_some() {
            self.host_joins(&room).await?;
        }
        match status {
            Status::Joined => self.start_dialing(&room),
            Status::Pending => {
                let (inner, r) = (self.clone(), room.clone());
                let task = tokio::spawn(async move { inner.join_loop(r).await });
                lock(&room.tasks).push(task.abort_handle());
            }
            Status::Denied | Status::Removed => {}
        }
        Ok(room)
    }

    /// Drops a room and everything stored for it on this device.
    pub(super) async fn forget_room(&self, id: &RoomId) -> Result<()> {
        let Some(room) = lock(&self.rooms).remove(id) else {
            return Ok(());
        };
        self.teardown(&room).await;
        let orphans = lock(&self.store).delete_room(id)?;
        for hash in orphans {
            let _ = std::fs::remove_file(self.blob_path(&hash));
        }
        let _ = self.ui.send(UiEvent::RoomRemoved {
            room_id: id.to_string(),
        });
        Ok(())
    }

    /// Stops all activity for a room. Its data stays on disk.
    pub(super) async fn teardown(&self, room: &Room) {
        self.stop_network(room);
        let router = lock(&room.router).take();
        if let Some(router) = router {
            let _ = router.shutdown().await;
        }
    }

    pub(super) fn stop_network(&self, room: &Room) {
        for task in lock(&room.tasks).drain(..) {
            task.abort();
        }
        for (_, peer) in lock(&room.peers).drain() {
            peer.conn.close(0u32.into(), b"leaving");
        }
        lock(&room.waiters).clear();
        let was_here = {
            let mut v = lock(&self.voice);
            if v.at.is_some_and(|(r, _)| r == room.id) {
                v.at = None;
                v.stream = None;
                true
            } else {
                false
            }
        };
        if was_here {
            self.drop_viewers();
            self.emit_my_voice();
        }
    }
}
