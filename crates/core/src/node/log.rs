//! The event log: appending, applying what arrives, and catching a peer up.

use super::*;

impl Inner {
    /// Appends an event signed with the room key. Only a device of the owner has it.
    pub(super) fn append_room(self: &Arc<Self>, room: &Arc<Room>, body: EventBody) -> Result<()> {
        let secret = room.signing_key().context("not the owner")?;
        let _guard = lock(&room.append);
        let seq = lock(&room.state).head(&room.id);
        let event = Event { ts: now_ms(), body };
        let ev = SignedEvent::create(&room.id, secret, seq, &event)?;
        self.apply(room, ev, None)?;
        Ok(())
    }

    /// Appends an event signed with our own key.
    pub(super) fn append_own(self: &Arc<Self>, room: &Arc<Room>, body: EventBody) -> Result<()> {
        self.append_own_at(room, body, now_ms())
    }

    pub(super) fn append_own_at(self: &Arc<Self>, room: &Arc<Room>, body: EventBody, ts: u64) -> Result<()> {
        let _guard = lock(&room.append);
        // Whose device this is comes before anything it says.
        if !matches!(body, EventBody::Cert { .. }) {
            if let Some(cert) = self.owed_cert(room) {
                self.append_own_locked(room, EventBody::Cert { cert }, now_ms())?;
            }
        }
        self.append_own_locked(room, body, ts)
    }

    /// The caller holds `room.append`.
    pub(super) fn append_own_locked(
        self: &Arc<Self>,
        room: &Arc<Room>,
        body: EventBody,
        ts: u64,
    ) -> Result<()> {
        let seq = {
            let st = lock(&room.state);
            ensure!(st.status == Status::Joined, "not a member of this chatroom");
            let me = st
                .member(&self.me)
                .filter(|m| m.active)
                .context("still syncing with the chatroom, try again in a moment")?;
            let seq = st.head(&self.me);
            ensure!(
                seq >= me.min_seq,
                "still syncing with the chatroom, try again in a moment"
            );
            seq
        };
        let event = Event { ts, body };
        let ev = SignedEvent::create(&room.id, &self.secret, seq, &event)?;
        self.apply(room, ev, None)?;
        Ok(())
    }

    /// Validates an event, stores it, updates the room, tells the UI and passes it on to
    /// every connected member except the one it came from.
    pub(super) fn apply(
        self: &Arc<Self>,
        room: &Arc<Room>,
        ev: SignedEvent,
        source: Option<PublicKey>,
    ) -> Result<Applied> {
        if source.is_some() && ev.author != room.id {
            // Nothing is taken in from someone the person has chosen to ignore. Their log
            // is picked up where it was left if that changes.
            // By what the device proved or what it is said to be: not proving it is no way
            // round being ignored.
            let (person, claimed) = {
                let st = lock(&room.state);
                (st.person_of(&ev.author), st.claimed_of(&ev.author))
            };
            let ignored = lock(&self.ignored);
            if ignored.contains(&person) || ignored.contains(&claimed) {
                return Ok(Applied::Dup);
            }
        }
        let from_room = ev.author == room.id;
        let effects = {
            let mut st = lock(&room.state);
            let event = match st.check(&room.id, &ev)? {
                Check::New(event) => event,
                Check::Dup => {
                    drop(st);
                    if ev.author == room.id {
                        self.room_dup(room, ev, source);
                    }
                    return Ok(Applied::Dup);
                }
                Check::Gap => return Ok(Applied::Gap),
            };
            let store = lock(&self.store);
            store.insert_event(&room.id, &ev)?;
            let mut effects = st.reduce(&ev, &event, now_ms());
            for effect in &mut effects {
                match effect {
                    Effect::Message(msg) => {
                        if let Some(image) = &mut msg.image {
                            if let Some(hash) = from_hex::<32>(&image.hash) {
                                image.available = self.blob_path(&hash).exists();
                                image.held = !image.available
                                    && self.hold_image(&st, &ev.author, image.size, msg.ts);
                                store.put_blob_ref(
                                    &room.id,
                                    &hash,
                                    image.size,
                                    image.available,
                                    image.held,
                                    now_ms(),
                                )?;
                                if !image.available && !image.held {
                                    room.blob_poke.notify_one();
                                }
                            }
                        }
                        store.insert_message(&room.id, &ev.author, ev.seq, msg)?
                    }
                    Effect::Trim { member, from } => {
                        store.trim_author(&room.id, member, *from)?;
                        // And the pictures that only the deleted messages showed.
                        for hash in store.sweep_blobs(&room.id)? {
                            let _ = std::fs::remove_file(self.blob_path(&hash));
                        }
                    }
                    _ => {}
                }
            }
            effects
        };

        for (id, peer) in lock(&room.peers).iter() {
            if Some(*id) != source {
                peer.send(PeerMsg::Events(vec![ev.clone()]));
            }
        }

        let mut changed = false;
        let mut trimmed = false;
        for effect in effects {
            match effect {
                Effect::Message(message) => {
                    let _ = self.ui.send(UiEvent::Message {
                        room_id: room.id.to_string(),
                        message,
                    });
                }
                Effect::Trim { .. } => trimmed = true,
                Effect::Changed => changed = true,
                Effect::Admitted(member) => {
                    changed = true;
                    lock(&room.dial_backoff).remove(&member);
                    room.poke.notify_one();
                    if member == self.me {
                        // The room may know us by an older name. Not from in here: the
                        // caller can be in the middle of a write of its own.
                        let (inner, r) = (self.clone(), room.clone());
                        tokio::spawn(async move {
                            inner.publish_cert(&r);
                            inner.publish_name(&r)
                        });
                    } else if lock(&room.state).person_of(&member) == self.person() {
                        self.hint_sibling(member);
                    }
                    self.settle_admitted(room, &member);
                }
                Effect::Removed(member) => {
                    changed = true;
                    // Someone who was removed and let back in sees their old removal again
                    // while catching up. Only one newer than our admission counts.
                    let stale = member == self.me
                        && lock(&room.state)
                            .admits
                            .get(&self.me)
                            .is_some_and(|a| a.seq > ev.seq);
                    if stale {
                    } else if member == self.me {
                        lock(&room.state).status = Status::Removed;
                        // Leave a moment for the event to reach the others through us.
                        let (inner, r) = (self.clone(), room.clone());
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            inner.stop_network(&r);
                            inner.emit_room(&r);
                        });
                    } else {
                        // Let them hear about it, then hang up.
                        let r = room.clone();
                        let inner = self.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            let peer = lock(&r.peers).remove(&member);
                            if let Some(peer) = peer {
                                peer.conn.close(0u32.into(), b"removed");
                                inner.emit_room(&r);
                            }
                        });
                    }
                }
            }
        }
        if changed {
            if let Err(err) = self.persist_room(room) {
                warn!("failed to save room: {err:#}");
            }
            self.emit_room(room);
        }
        if trimmed {
            // Messages the interface may be showing are gone.
            let _ = self.ui.send(UiEvent::Resync);
        }
        if from_room {
            *lock(&room.digest) = None;
            if room.signing_key().is_some() {
                // The owner's other devices compare room logs.
                self.broadcast_profile();
            }
        }
        Ok(Applied::New)
    }

    pub(super) fn heads(&self, room: &Room) -> Vec<(PublicKey, u64)> {
        lock(&room.state)
            .heads
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect()
    }

    /// The heads to tell a peer about. For the devices of someone being ignored it claims
    /// to have everything, so that nothing of theirs is sent.
    pub(super) fn have_heads(&self, room: &Room) -> Vec<(PublicKey, u64)> {
        let ignored = lock(&self.ignored).clone();
        let st = lock(&room.state);
        let mut heads = st.heads.clone();
        if !ignored.is_empty() {
            for (device, member) in &st.members {
                if ignored.contains(&member.person) {
                    heads.insert(*device, u64::MAX);
                }
            }
        }
        heads.into_iter().collect()
    }

    /// Sends a peer everything we have that it reported not having, a frame at a time as
    /// the connection takes them. The room's own events go first: they are what makes the
    /// rest acceptable. Runs until there is nothing left, including what arrived meanwhile.
    pub(super) async fn send_missing(
        self: Arc<Self>,
        room: Arc<Room>,
        theirs: Vec<(PublicKey, u64)>,
        tx: mpsc::Sender<PeerMsg>,
        budget: Arc<Mutex<Bucket>>,
    ) {
        let mut sent: HashMap<PublicKey, u64> = theirs.into_iter().collect();
        loop {
            let mut mine = self.heads(&room);
            mine.sort_by_key(|(author, _)| (*author != room.id, *author));
            let mut any = false;
            for (author, head) in mine {
                loop {
                    let from = sent.get(&author).copied().unwrap_or(0);
                    if from >= head {
                        break;
                    }
                    let batch = {
                        let store = lock(&self.store);
                        store.events_from(&room.id, &author, from, EVENT_BATCH)
                    };
                    let mut batch = match batch {
                        Ok(batch) => batch,
                        Err(err) => {
                            warn!("failed to read events: {err:#}");
                            return;
                        }
                    };
                    // Never more than fits in a frame, however long the messages are.
                    let mut bytes = 0;
                    let fits = batch
                        .iter()
                        .take_while(|ev| {
                            bytes += ev.payload.len() + 128;
                            bytes <= BATCH_BYTES
                        })
                        .count();
                    batch.truncate(fits.max(1));
                    let Some(last) = batch.last() else { break };
                    sent.insert(author, last.seq + 1);
                    any = true;
                    let bytes: usize = batch.iter().map(|ev| ev.payload.len()).sum();
                    let wait = lock(&budget).take(bytes as f64);
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                    if tx.send(PeerMsg::Events(batch)).await.is_err() {
                        return;
                    }
                }
            }
            if !any {
                return;
            }
        }
    }
}
