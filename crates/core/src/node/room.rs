//! A room on this device: making, joining, loading, leaving, and its view for the interface.

use super::*;

/// What the tables derived from the log (messages, pictures) were last built by. Raise it
/// when a release changes what the log is taken to show, and every room is gone over
/// once more when it is next loaded.
const PROJECTION: u64 = 1;

impl Node {
    pub async fn create_room(&self, name: &str) -> Result<RoomView> {
        let inner = &self.0;
        let name = clean_name(name)?;
        let my_name = inner.require_name()?;
        let secret = SecretKey::generate();
        let id = RoomId::from_key(secret.public());
        let row = RoomRow {
            id,
            secret: Some(SecretBytes(secret.to_bytes())),
            name: name.clone(),
            status: Status::Joined,
            owner: Some(inner.me),
            my_admit: None,
        };
        {
            let store = lock(&inner.store);
            store.atomic(|| {
                store.put_room(&row, now_ms())?;
                store.kv_set_u64(&keys::projection(&id), PROJECTION)?;
                store.put_profile_room(&id, true, now_ms())
            })?;
        }
        let made = async {
            let room = inner.load_room(row).await?;
            let text: ChannelId = rand::random();
            let voice = loop {
                let id: ChannelId = rand::random();
                if id != text {
                    break id;
                }
            };
            // A device linked to a profile makes the room for the person, not for itself.
            let person = inner.person();
            let admit = match person.is_device(&inner.me) {
                true => EventBody::Admit {
                    member: inner.me,
                    name: my_name,
                },
                false => EventBody::AdmitDevice {
                    device: inner.me,
                    person,
                    name: my_name,
                },
            };
            // All four or none: a room is never left half made.
            inner.append_room_many(
                &room,
                vec![
                    EventBody::RoomMeta {
                        name,
                        owner: inner.me,
                    },
                    EventBody::Channel {
                        id: text,
                        kind: ChannelKind::Text,
                        name: "general".into(),
                    },
                    EventBody::Channel {
                        id: voice,
                        kind: ChannelKind::Voice,
                        name: "General".into(),
                    },
                    admit,
                ],
            )?;
            anyhow::Ok(room)
        };
        let room = match made.await {
            Ok(room) => room,
            Err(err) => {
                if let Err(again) = inner.forget_room(&id).await {
                    warn!("could not clear away a chatroom that failed to be made: {again:#}");
                }
                lock(&inner.store).put_profile_room(&id, false, now_ms())?;
                return Err(err);
            }
        };
        inner.publish_cert(&room);
        inner.broadcast_profile();
        Ok(inner.room_view(&room))
    }

    /// Asks to join the room whose invite code is `code`: the room's ID, and after it the
    /// part of the code its owner can replace, if there is one.
    pub async fn join_room(&self, code: &str) -> Result<RoomView> {
        let inner = &self.0;
        inner.require_name()?;
        let (id, token) = parse_invite(code).context("that is not a valid invite code")?;
        // Whatever kind of ID it is: it is the bare keys that are compared.
        ensure!(
            id.key() != inner.me.key() && id.key() != inner.person().key(),
            "that is your own ID, not a chatroom invite"
        );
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
        {
            let store = lock(&inner.store);
            store.atomic(|| {
                store.put_profile_room(&id, true, now_ms())?;
                match token {
                    Some(token) => store.kv_set(&keys::invite(&id), &token),
                    None => Ok(()),
                }
            })?;
        }
        let room = inner.start_join(id).await?;
        inner.broadcast_profile();
        Ok(inner.room_view(&room))
    }

    /// Forgets a room, here and on this person's other devices. If we own it, nobody new can
    /// join afterwards.
    pub async fn leave_room(&self, room: &RoomId) -> Result<()> {
        lock(&self.0.store).put_profile_room(room, false, now_ms())?;
        self.0.forget_room(room).await?;
        self.0.broadcast_profile();
        Ok(())
    }
}

/// An invite code: 64 hex characters of room ID, then perhaps 16 of token.
pub(super) fn parse_invite(code: &str) -> Option<(RoomId, Option<InviteToken>)> {
    let code = code.trim().to_ascii_lowercase();
    if !code.is_ascii() || !matches!(code.len(), 64 | 80) {
        return None;
    }
    let id = parse_room(&code[..64]).ok()?;
    let token = match code.len() {
        64 => None,
        _ => Some(from_hex::<8>(&code[64..])?),
    };
    Some((id, token))
}

impl Inner {
    pub(super) fn room(&self, id: &RoomId) -> Result<Arc<Room>> {
        lock(&self.rooms)
            .get(id)
            .cloned()
            .context("no such chatroom")
    }

    pub(super) fn room_view(&self, room: &Room) -> RoomView {
        let person = self.person();
        let (online, mut in_voice): (HashSet<DeviceId>, Vec<_>) = {
            let peers = lock(&room.peers);
            (
                peers.keys().copied().collect(),
                peers
                    .iter()
                    .filter_map(|(id, p)| {
                        p.voice
                            .map(|channel| (*id, channel, p.muted, p.stream.clone()))
                    })
                    .collect(),
            )
        };
        {
            let v = lock(&self.voice);
            if let Some(channel) = v.channel_in(&room.id) {
                in_voice.push((self.me, channel, v.muted, v.title()));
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
        // ID-AUDIT: this is shown as a number of people, but the list holds devices and
        // people alike (`Asker`): declining a linked device, which names its person with a
        // certificate, adds two entries and counts as two. Declining a first device adds
        // one. Left as it was.
        let declined = lock(&room.declined).len();
        let latest = lock(&self.store)
            .latest_messages(&room.id)
            .unwrap_or_default();
        let st = lock(&room.state);
        let joined = st.status == Status::Joined;
        // One entry per person, however many devices they have.
        let mut members: Vec<(PersonId, MemberView)> = Vec::new();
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
            status: st.status,
            is_owner: room.secret.is_some(),
            mine: room.secret.is_some()
                || st.owner.is_some_and(|owner| st.person_of(&owner) == person),
            channels: st
                .channels
                .iter()
                .map(|c| ChannelView {
                    id: c.id,
                    kind: c.kind,
                    name: c.name.clone(),
                    latest_ts: latest.get(&c.id).copied().unwrap_or(0),
                })
                .collect(),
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
        if room.is_closed() {
            return;
        }
        self.emit(UiEvent::Room {
            room: self.room_view(room),
        });
    }

    /// The room's row as the state has it.
    pub(super) fn room_row(&self, room: &Room, st: &RoomState) -> RoomRow {
        RoomRow {
            id: room.id,
            secret: room.secret.as_ref().map(|s| SecretBytes(s.to_bytes())),
            name: st.name.clone(),
            status: st.status,
            owner: st.owner,
            my_admit: st.admits.get(&self.me).cloned(),
        }
    }

    pub(super) fn persist_room(&self, room: &Room) -> Result<()> {
        ensure!(!room.is_closed(), "this chatroom has been left");
        let st = lock(&room.state);
        let row = self.room_row(room, &st);
        lock(&self.store).put_room(&row, now_ms())
    }

    /// Rebuilds a room from disk and starts whatever it needs: the join endpoint if we own
    /// it, the dial loop if we are a member, the join loop if we are still waiting.
    pub(super) async fn load_room(self: &Arc<Self>, row: RoomRow) -> Result<Arc<Room>> {
        ensure!(!self.closing.load(Ordering::Relaxed), "shutting down");
        let (st, invite, closed, declined, key_copy, heals, fresh) = {
            let store = lock(&self.store);
            // Whatever the log shows that the tables made from it lack is put back, once
            // per room and version: older versions could lose such rows.
            let repair = store.kv_u64(&keys::projection(&row.id))? < PROJECTION;
            let mut st = store.atomic(|| {
                let st = self.replay(
                    &store,
                    row.id,
                    row.status,
                    row.name.clone(),
                    row.owner,
                    repair,
                )?;
                if repair {
                    store.kv_set_u64(&keys::projection(&row.id), PROJECTION)?;
                }
                Ok(st)
            })?;
            st.join_requests = store.join_requests(&row.id)?;
            // Ones nobody answered in a week are let go.
            let cutoff = now_ms().saturating_sub(join::JOIN_REQUEST_TTL);
            for stale in st.join_requests.iter().filter(|r| r.ts < cutoff) {
                store.delete_join_request(&row.id, &stale.requester)?;
            }
            st.join_requests.retain(|r| r.ts >= cutoff);
            // Until the log says otherwise.
            if st.owner.is_none() {
                st.owner = row.owner;
            }
            if let Some(admit) = row.my_admit.clone() {
                st.admits.entry(self.me).or_insert(admit);
            }
            (
                st,
                store
                    .kv_get(&keys::invite(&row.id))?
                    .and_then(|b| InviteToken::try_from(b).ok()),
                store.kv_get(&keys::closed(&row.id))?.is_some(),
                store.declined(&row.id)?,
                store
                    .secret_get(&keys::room_key(&row.id))?
                    .map(|b| SecretKey::from_bytes(&b.0))
                    .filter(|key| RoomId::from_key(key.public()) == row.id && row.secret.is_none()),
                store
                    .kv_get(&keys::heal(&row.id))?
                    .and_then(|b| postcard::from_bytes(&b).ok())
                    .unwrap_or_default(),
                store.kv_get(&keys::fresh(&row.id))?.is_some(),
            )
        };
        let status = st.status;
        let room = Arc::new(Room {
            id: row.id,
            secret: row.secret.map(|s| SecretKey::from_bytes(&s.0)),
            key_copy: key_copy.map(OnceLock::from).unwrap_or_default(),
            remote_requests: Mutex::new(HashMap::new()),
            stood_in: AtomicBool::new(false),
            conflicts_seen: Mutex::new(HashSet::new()),
            heals: Mutex::new(heals),
            owner_lock: Mutex::new(()),
            digest: Mutex::new(None),
            log_sent: Mutex::new(HashMap::new()),
            state: Mutex::new(st),
            peers: Mutex::new(HashMap::new()),
            dialing: Mutex::new(HashSet::new()),
            dial_backoff: Mutex::default(),
            budgets: Mutex::new(HashMap::new()),
            stalled: Mutex::new(HashSet::new()),
            own_claim: Mutex::new(HashMap::new()),
            on_network: AtomicBool::new(false),
            fresh: AtomicBool::new(fresh),
            new_since: fresh.then(Instant::now),
            told_removed: Mutex::new(HashMap::new()),
            waiters: Mutex::new(HashMap::new()),
            tasks: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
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
            if let Err(err) = self.host_joins(&room).await {
                // The room is still ours and still works; `standby_loop` tries again.
                warn!(room = %room.id.fmt_short(), "could not open the chatroom to join requests: {err:#}");
                room.stood_in.store(true, Ordering::Relaxed);
            }
        }
        match status {
            Status::Joined => self.start_dialing(&room),
            Status::Pending => {
                let (inner, r) = (self.clone(), room.clone());
                room.spawn(async move { inner.join_loop(r).await });
            }
            Status::Denied | Status::Removed => {}
        }
        Ok(room)
    }

    /// Drops a room and everything stored for it on this device.
    pub(super) async fn forget_room(&self, id: &RoomId) -> Result<()> {
        let Some(room) = lock(&self.rooms).remove(id) else {
            // Not loaded, but perhaps stored: a room that failed to load can still be left.
            let orphans = lock(&self.store).delete_room(id)?;
            self.remove_blobs(orphans).await;
            return Ok(());
        };
        self.teardown(&room).await;
        // After anything of the room's that was mid-write has finished or been refused:
        // both the room's lock and the store's are taken by every write.
        let orphans = {
            let _writes = lock(&room.append);
            let _state = lock(&room.state);
            lock(&self.store).delete_room(id)?
        };
        self.remove_blobs(orphans).await;
        self.emit(UiEvent::RoomRemoved {
            room_id: id.to_string(),
        });
        Ok(())
    }

    /// Stops all activity for a room, for good. Its data stays on disk.
    pub(super) async fn teardown(&self, room: &Room) {
        room.closed.store(true, Ordering::Relaxed);
        self.stop_network(room);
        let router = lock(&room.router).take();
        if let Some(router) = router {
            let _ = router.shutdown().await;
        }
    }

    /// Takes a room off the network: its tasks, its connections, our voice if it is there.
    pub(super) fn stop_network(&self, room: &Room) {
        room.on_network.store(false, Ordering::Relaxed);
        for task in lock(&room.tasks).drain(..) {
            task.abort();
        }
        lock(&room.dialing).clear();
        for (_, peer) in lock(&room.peers).drain() {
            peer.conn.close(0u32.into(), b"leaving");
        }
        lock(&room.waiters).clear();
        let was_here = {
            let mut v = lock(&self.voice);
            match v.channel_in(&room.id) {
                Some(_) => {
                    v.at = None;
                    v.showing = None;
                    v.viewers.clear();
                    true
                }
                None => false,
            }
        };
        if was_here {
            self.publish_viewers(false);
            self.emit_my_voice();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_codes() {
        let id = RoomId::from_key(SecretKey::generate().public());
        assert_eq!(parse_invite(&format!(" {id} ")), Some((id, None)));
        let code = format!("{id}0102030405060708").to_uppercase();
        assert_eq!(
            parse_invite(&code),
            Some((id, Some([1, 2, 3, 4, 5, 6, 7, 8])))
        );
        assert_eq!(parse_invite(&format!("{id}01")), None);
        assert_eq!(parse_invite("é".repeat(32).as_str()), None);
    }
}
