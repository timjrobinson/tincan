//! Repairing a room log that two of the owner's devices both wrote to.

use super::*;

impl Inner {
    /// A room event has arrived under a number we hold another event for. If it really is a
    /// different event signed with the room key, two of the owner's devices each signed
    /// one while out of touch. Everyone keeps the one with the smaller signature, so logs
    /// come out the same; and since members acted on one or the other, an owner's device
    /// says both again (`heal_local`).
    pub(super) fn room_dup(self: &Arc<Self>, room: &Arc<Room>, ev: SignedEvent, source: Option<PublicKey>) {
        let Ok(Some(mine)) = lock(&self.store).event_at(&room.id, &room.id, ev.seq) else {
            return;
        };
        let (ours, theirs) = (mine.sig.to_bytes(), ev.sig.to_bytes());
        if ours == theirs || ev.verify(&room.id).is_err() {
            return;
        }
        {
            let mut seen = lock(&room.conflicts_seen);
            if seen.len() >= MAX_CONFLICTS || !seen.insert(theirs) {
                return;
            }
        }
        warn!(room = %room.id.fmt_short(), seq = ev.seq, "two different room events with one number");
        if theirs < ours {
            if let Err(err) = lock(&self.store).replace_event(&room.id, &ev) {
                warn!("failed to store a room event: {err:#}");
            }
            *lock(&room.digest) = None;
        }
        // On to everyone else, so that it reaches all who hold the other one; and ours back
        // to where this came from.
        for (id, peer) in lock(&room.peers).iter() {
            match Some(*id) == source {
                true => peer.send(PeerMsg::Events(vec![mine.clone()])),
                false => peer.send(PeerMsg::Events(vec![ev.clone()])),
            }
        }
        if room.signing_key().is_some() {
            {
                let mut heals = lock(&room.heals);
                heals.push((mine, ev));
                self.save_heals(room, &heals);
            }
            self.broadcast_profile();
            let (inner, room) = (self.clone(), room.clone());
            tokio::spawn(async move { inner.run_heals(&room).await });
        }
    }

    pub(super) fn save_heals(&self, room: &Room, heals: &[(SignedEvent, SignedEvent)]) {
        let key = format!("heal:{}", room.id);
        let store = lock(&self.store);
        let saved = match heals.is_empty() {
            true => store.kv_delete(&key),
            false => postcard::to_stdvec(heals)
                .map_err(Into::into)
                .and_then(|bytes| store.kv_set(&key, &bytes)),
        };
        if let Err(err) = saved {
            warn!("failed to save a room repair: {err:#}");
        }
    }

    /// Has an owner's device say again what conflicting room events said. Tried until it
    /// has been done: the device that should do it may be out of reach for now.
    pub(super) async fn run_heals(self: &Arc<Self>, room: &Arc<Room>) {
        loop {
            let Some((a, b)) = lock(&room.heals).first().cloned() else {
                return;
            };
            let cmd = OwnerCmd::Heal { a: a.clone(), b };
            let done = match self.owner_route(room) {
                Ok(Route::Here) => self.owner_local(room, cmd),
                Ok(Route::Via(device)) => self.relay(device, room.id, cmd).await,
                Err(err) => Err(err),
            };
            if let Err(err) = done {
                debug!("could not repair the room log yet: {err:#}");
                return;
            }
            let mut heals = lock(&room.heals);
            heals.retain(|(first, _)| first.sig != a.sig);
            self.save_heals(room, &heals);
        }
    }

    /// Says again, as new room events, what two conflicting ones said. A member holds one
    /// of the two and has acted on it; after this everyone has acted on both, last and in
    /// the same order. Anything already said again since is left out, so doing this twice
    /// adds nothing.
    pub(super) fn heal_local(self: &Arc<Self>, room: &Arc<Room>, a: SignedEvent, b: SignedEvent) -> Result<()> {
        ensure!(
            a.author == room.id && b.author == room.id && a.seq == b.seq && a.sig != b.sig,
            "not two room events with one number"
        );
        let mut pair = [(a.verify(&room.id)?, a), (b.verify(&room.id)?, b)];
        pair.sort_by_key(|(_, ev)| ev.sig.to_bytes());
        let _guard = lock(&room.healing);
        let mut since: Vec<EventBody> = lock(&self.store)
            .events_from(&room.id, &room.id, pair[0].1.seq + 1, 100_000)?
            .iter()
            .filter_map(|ev| postcard::from_bytes::<Event>(&ev.payload).ok())
            .map(|event| event.body)
            .collect();
        for (event, _) in pair {
            if !since.contains(&event.body) {
                self.append_room(room, event.body.clone())?;
                since.push(event.body);
            }
        }
        Ok(())
    }

    /// How many room-key events we hold up to `upto`, and a digest of their signatures.
    pub(super) fn room_digest(&self, room: &Room, upto: u64) -> (u64, [u8; 32]) {
        let head = lock(&room.state).head(&room.id);
        if let Some(known) = lock(&room.digest).filter(|(n, _)| *n == upto && upto == head) {
            return known;
        }
        let events = lock(&self.store)
            .events_from(&room.id, &room.id, 0, 100_000)
            .unwrap_or_default();
        let mut hasher = blake3::Hasher::new();
        let mut count = 0;
        for ev in events.iter().filter(|ev| ev.seq < upto) {
            hasher.update(&ev.sig.to_bytes());
            count += 1;
        }
        let digest = (count, *hasher.finalize().as_bytes());
        if upto == head {
            *lock(&room.digest) = Some(digest);
        }
        digest
    }
}
