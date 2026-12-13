//! The event log: appending, taking in what arrives, and catching a peer up.
//!
//! Everything that changes a room goes through [`Inner::apply_batch`]: the events are
//! checked, stored, folded into the room's state and their consequences written, all in
//! one database transaction. Only once that is committed is anyone told (the interface,
//! other members). If it fails, nothing is kept and the state is rebuilt from the store.

use super::*;

/// What became of a batch of events.
#[derive(Default)]
pub(super) struct Outcome {
    /// How many were new and are now in the log.
    pub(super) new: usize,
    /// One came before its predecessor: there is something to ask for.
    pub(super) gap: bool,
}

/// What a committed batch leaves to be done once the locks are let go.
struct After {
    new: Vec<SignedEvent>,
    effects: Vec<(u64, Effect)>,
    messages: Vec<MessageView>,
    /// Room events that came in under a number we hold another event for.
    doubles: Vec<SignedEvent>,
    /// Image files nothing refers to any more.
    orphans: Vec<BlobHash>,
    fetch: bool,
    trimmed: bool,
    /// Our standing in the room before the batch and after it.
    status: (Status, Status),
}

impl Inner {
    /// Appends an event signed with the room key. Only a device of the owner has it.
    pub(super) fn append_room(self: &Arc<Self>, room: &Arc<Room>, body: EventBody) -> Result<()> {
        self.append_room_many(room, vec![body])
    }

    /// Appends several room events, all or none: nobody ever sees half of an action that
    /// takes more than one (a new room, a person with two devices being removed).
    pub(super) fn append_room_many(
        self: &Arc<Self>,
        room: &Arc<Room>,
        bodies: Vec<EventBody>,
    ) -> Result<()> {
        let secret = room.signing_key().context("not the owner")?;
        let _guard = lock(&room.append);
        let first = lock(&room.state).head(&room.id.as_author());
        let ts = now_ms();
        let count = bodies.len();
        let events = bodies
            .into_iter()
            .enumerate()
            .map(|(i, body)| {
                let seq = first
                    .checked_add(i as u64)
                    .context("the chatroom's log is full")?;
                SignedEvent::create(&room.id, secret, seq, &Event { ts, body })
            })
            .collect::<Result<Vec<_>>>()?;
        // All of them or none: if another device's event took one of these numbers in the
        // meantime, the rest must not go in without it.
        let outcome = self.apply(room, events, None, true)?;
        debug_assert_eq!(outcome.new, count);
        Ok(())
    }

    /// Appends an event signed with our own key.
    pub(super) fn append_own(self: &Arc<Self>, room: &Arc<Room>, body: EventBody) -> Result<()> {
        self.append_own_at(room, body, now_ms())
    }

    pub(super) fn append_own_at(
        self: &Arc<Self>,
        room: &Arc<Room>,
        body: EventBody,
        ts: u64,
    ) -> Result<()> {
        let _guard = lock(&room.append);
        let mut events = Vec::new();
        let mut seq = self.own_seq(room)?;
        // Whose device this is comes before anything it says.
        if !matches!(body, EventBody::Cert { .. }) {
            if let Some(cert) = self.owed_cert(room) {
                let event = Event {
                    ts: now_ms(),
                    body: EventBody::Cert { cert },
                };
                events.push(SignedEvent::create(&room.id, &self.secret, seq, &event)?);
                seq = seq.checked_add(1).context("this device's log is full")?;
            }
        }
        events.push(SignedEvent::create(
            &room.id,
            &self.secret,
            seq,
            &Event { ts, body },
        )?);
        let count = events.len();
        let outcome = self.apply_batch(room, events, None)?;
        ensure!(outcome.new == count, "could not be written. Try again");
        Ok(())
    }

    /// The number our next event takes, if we may write one now. The caller holds
    /// `room.append`.
    pub(super) fn own_seq(&self, room: &Room) -> Result<u64> {
        const SYNCING: &str = "still syncing with the chatroom, try again in a moment";
        let st = lock(&room.state);
        ensure!(st.status == Status::Joined, "not a member of this chatroom");
        let me = st.member(&self.me).filter(|m| m.active).context(SYNCING)?;
        let seq = st.head(&self.me.as_author());
        // After being let back in: our earlier events have to be here again first.
        ensure!(seq >= me.min_seq, SYNCING);
        // A device that has only just joined may have been here before (a reinstall, a
        // restored backup). Until a member has said what it holds of ours, and we hold as
        // much, a number we pick could be one already used.
        ensure!(!room.fresh.load(Ordering::Relaxed), SYNCING);
        let claimed = lock(&room.own_claim)
            .values()
            .filter(|(_, at)| at.elapsed() < OWN_CLAIM_TTL)
            .map(|(head, _)| *head)
            .max()
            .unwrap_or(0);
        let cutoff = me.cutoff.unwrap_or(u64::MAX);
        ensure!(seq >= claimed.min(cutoff), SYNCING);
        Ok(seq)
    }

    /// A member said how much it holds of what this device wrote.
    pub(super) fn note_own_claim(
        self: &Arc<Self>,
        room: &Arc<Room>,
        from: DeviceId,
        theirs: &[(Author, u64)],
    ) {
        let claimed = theirs
            .iter()
            .find(|(author, _)| *author == self.me.as_author())
            .map_or(0, |(_, head)| *head);
        if claimed == u64::MAX {
            // "Everything" is what a device says of someone it ignores: it tells us
            // nothing about what there is of ours.
            return;
        }
        {
            let ours = lock(&room.state).head(&self.me.as_author());
            let mut claims = lock(&room.own_claim);
            claims.retain(|_, (_, at)| at.elapsed() < OWN_CLAIM_FORGET);
            if claimed <= ours {
                claims.remove(&from);
            } else if let Some((head, _)) = claims.get_mut(&from) {
                // Saying it again does not make it hold longer: a device that claims and
                // never sends could otherwise keep us from writing for good. The time
                // runs from its first claim, and it is not heard on this for a while
                // after.
                *head = (*head).max(claimed);
            } else if claims.len() < MAX_MEMBERS {
                claims.insert(from, (claimed, Instant::now()));
            }
        }
        if room.fresh.swap(false, Ordering::Relaxed) {
            if let Err(err) = lock(&self.store).kv_delete(&keys::fresh(&room.id)) {
                warn!("failed to record that a room has been heard from: {err:#}");
            }
            // What was waiting for this: saying who we are.
            let (inner, room) = (self.clone(), room.clone());
            room.clone().spawn(async move {
                // Our own earlier events, if any, are on their way: let them land first.
                tokio::time::sleep(Duration::from_millis(300)).await;
                inner.publish_cert(&room);
                inner.publish_name(&room);
            });
        }
    }

    /// Validates events, stores them, updates the room, tells the interface and passes
    /// them on to every connected member except the one they came from.
    ///
    /// An event that cannot be taken (badly signed, not allowed, out of order) is left
    /// out and the rest go on. An error means the database failed: nothing was kept.
    pub(super) fn apply_batch(
        self: &Arc<Self>,
        room: &Arc<Room>,
        events: Vec<SignedEvent>,
        source: Option<DeviceId>,
    ) -> Result<Outcome> {
        self.apply(room, events, source, false)
    }

    /// `apply_batch`. With `whole`, an event that cannot be taken undoes the others too.
    fn apply(
        self: &Arc<Self>,
        room: &Arc<Room>,
        events: Vec<SignedEvent>,
        source: Option<DeviceId>,
        whole: bool,
    ) -> Result<Outcome> {
        const MEANWHILE: &str = "the chatroom changed meanwhile. Try again";
        let ignored = lock(&self.ignored).clone();
        let mut outcome = Outcome::default();
        let mut after;
        let mut refused = false;
        {
            let mut st = lock(&room.state);
            let store = lock(&self.store);
            // Under the locks that leaving takes before it deletes: a write that waited
            // for them must not bring the room back.
            ensure!(!room.is_closed(), "this chatroom has been left");
            // What the store holds, to go back to if this cannot be written.
            let before = (st.status, st.name.clone(), st.owner);
            after = After {
                new: Vec::new(),
                effects: Vec::new(),
                messages: Vec::new(),
                doubles: Vec::new(),
                orphans: Vec::new(),
                fetch: false,
                trimmed: false,
                status: (st.status, st.status),
            };
            let done = store.atomic(|| {
                for ev in events {
                    let member = ev.author.device_in(&room.id);
                    if let Some(device) = member.filter(|_| source.is_some() && !ignored.is_empty()) {
                        // Nothing is taken in from someone the person has chosen to ignore.
                        // Their log is picked up where it was left if that changes. By what
                        // the device proved or what it is said to be: not proving it is no
                        // way round being ignored.
                        if ignored.contains(&st.person_of(&device))
                            || ignored.contains(&st.claimed_of(&device))
                        {
                            continue;
                        }
                    }
                    let checked = st.check(&room.id, &ev);
                    if whole && !matches!(checked, Ok(Check::New(_))) {
                        refused = true;
                        bail!(MEANWHILE);
                    }
                    let event = match checked {
                        Ok(Check::New(event)) => event,
                        Ok(Check::Dup) => {
                            if ev.author.is_room(&room.id) {
                                after.doubles.push(ev);
                            }
                            continue;
                        }
                        Ok(Check::Gap) => {
                            outcome.gap = true;
                            continue;
                        }
                        Err(err) => {
                            if err.chain().any(|cause| cause.is::<Unreadable>()) {
                                // Written by a newer version. Asking for it again and
                                // again would get the same event again and again.
                                if lock(&room.stalled).insert(ev.author) {
                                    warn!(
                                        room = %room.id.fmt_short(), author = %ev.author.fmt_short(),
                                        "an event from a newer version of Tincan: update to follow this device"
                                    );
                                }
                            } else {
                                debug!("rejected event: {err:#}");
                            }
                            continue;
                        }
                    };
                    store.insert_event(&room.id, &ev)?;
                    for effect in st.reduce(&ev, &event, now_ms()) {
                        match &effect {
                            Effect::Message(msg) => {
                                let posted = source.is_none() && ev.author == self.me.as_author();
                                after.messages.push(self.record_message(
                                    &store, &st, room, msg, posted, &mut after.fetch,
                                )?);
                            }
                            Effect::Trim { member, from } => {
                                store.trim_author(&room.id, member, *from)?;
                                // And the pictures that only the deleted messages showed.
                                after.orphans.extend(store.sweep_blobs(&room.id)?);
                                after.trimmed = true;
                            }
                            _ => {}
                        }
                        after.effects.push((ev.seq, effect));
                    }
                    after.new.push(ev);
                }
                // Part of the same write: our status and admission follow from these.
                self.settle_status(&mut st, &after.effects);
                after.status.1 = st.status;
                if !after.effects.is_empty() {
                    store.put_room(&self.room_row(room, &st), now_ms())?;
                }
                Ok(())
            });
            if let Err(err) = done {
                // The state has run ahead of what is stored. Back to what is.
                match self.replay(&store, room.id, before.0, before.1, before.2, false) {
                    Ok(mut rebuilt) => {
                        rebuilt.join_requests = std::mem::take(&mut st.join_requests);
                        if let Some(admit) = st.admits.get(&self.me) {
                            rebuilt
                                .admits
                                .entry(self.me)
                                .or_insert_with(|| admit.clone());
                        }
                        *st = rebuilt;
                    }
                    Err(again) => warn!("could not rebuild a room after a failed write: {again:#}"),
                }
                return Err(match refused {
                    true => err,
                    false => err.context("could not save to the database"),
                });
            }
            if after.trimmed {
                // What was deleted may have left its mark on the state (a name, a
                // certificate): the state is what the log that is left says.
                match self.replay(&store, room.id, st.status, st.name.clone(), st.owner, false) {
                    Ok(mut rebuilt) => {
                        rebuilt.join_requests = std::mem::take(&mut st.join_requests);
                        for (device, admit) in &st.admits {
                            rebuilt
                                .admits
                                .entry(*device)
                                .or_insert_with(|| admit.clone());
                        }
                        *st = rebuilt;
                    }
                    Err(err) => warn!("could not rebuild a room after deleting from it: {err:#}"),
                }
            }
        }
        outcome.new = after.new.len();
        self.after_commit(room, after, source);
        Ok(outcome)
    }

    /// Stores what a message shows, and returns it as the interface takes it.
    fn record_message(
        &self,
        store: &Store,
        st: &RoomState,
        room: &Room,
        msg: &Message,
        posted: bool,
        fetch: &mut bool,
    ) -> Result<MessageView> {
        let blob = match &msg.image {
            Some(image) => {
                let have = self.blob_path(&image.hash).exists();
                let held = !have && self.hold_image(st, &msg.author, image.size, msg.ts);
                let blob = store.put_blob_ref(
                    &room.id,
                    NewBlob {
                        hash: image.hash,
                        size: image.size,
                        have,
                        held,
                        posted,
                        now: now_ms(),
                    },
                )?;
                *fetch |= !blob.have && !blob.held;
                Some(blob)
            }
            None => None,
        };
        store.insert_message(&room.id, msg)?;
        Ok(MessageView::new(msg, blob))
    }

    /// Our own standing in the room, as a batch's effects leave it.
    fn settle_status(&self, st: &mut RoomState, effects: &[(u64, Effect)]) {
        for (seq, effect) in effects {
            match effect {
                Effect::Removed(member) if *member == self.me => {
                    // Someone who was removed and let back in sees their old removal again
                    // while catching up. Only one newer than our admission counts.
                    let stale = st.admits.get(&self.me).is_some_and(|a| a.seq > *seq);
                    if !stale {
                        st.status = Status::Removed;
                    }
                }
                // Let back in, and heard of it through the log rather than by asking.
                Effect::Admitted(member) if *member == self.me && st.status == Status::Removed => {
                    st.status = Status::Joined;
                }
                _ => {}
            }
        }
    }

    /// Everything a committed batch calls for that needs no lock held across it.
    fn after_commit(self: &Arc<Self>, room: &Arc<Room>, after: After, source: Option<DeviceId>) {
        for hash in &after.orphans {
            let _ = std::fs::remove_file(self.blob_path(hash));
        }
        if after.fetch {
            room.blob_poke.notify_one();
        }
        for ev in after.doubles {
            self.room_dup(room, ev, source);
        }
        if after.new.is_empty() {
            return;
        }
        self.forward(room, &after.new, source);
        for message in after.messages {
            self.emit(UiEvent::Message {
                room_id: room.id.to_string(),
                message,
            });
        }
        let from_room = after.new.iter().any(|ev| ev.author.is_room(&room.id));
        let mut changed = false;
        for (_, effect) in after.effects {
            match effect {
                Effect::Message(_) | Effect::Trim { .. } => {}
                Effect::Changed => changed = true,
                Effect::Admitted(member) => {
                    changed = true;
                    lock(&room.dial_backoff).clear(&member);
                    room.poke.notify_one();
                    if member == self.me {
                        // The room may know us by an older name. Not from in here: the
                        // caller can be in the middle of a write of its own.
                        let (inner, r) = (self.clone(), room.clone());
                        room.spawn(async move {
                            inner.publish_cert(&r);
                            inner.publish_name(&r);
                        });
                    } else if lock(&room.state).claimed_of(&member) == self.person() {
                        self.hint_sibling(member);
                    }
                    self.settle_admitted(room, &member);
                }
                Effect::Removed(member) => {
                    changed = true;
                    if member == self.me {
                        continue;
                    }
                    // An old removal replayed while catching up, of someone let back in
                    // since: their connection is as good as it was.
                    if lock(&room.state).member(&member).is_some_and(|m| m.active) {
                        continue;
                    }
                    // It gets nothing more from us from this moment; the connection is
                    // kept a little longer so that it hears of its removal through it.
                    let conn_id = {
                        let mut peers = lock(&room.peers);
                        peers.get_mut(&member).map(|peer| {
                            peer.revoked = true;
                            peer.conn_id
                        })
                    };
                    let Some(conn_id) = conn_id else { continue };
                    self.drop_viewer(member, conn_id);
                    let (inner, r) = (self.clone(), room.clone());
                    room.spawn(async move {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        let peer = {
                            let mut peers = lock(&r.peers);
                            match peers
                                .get(&member)
                                .is_some_and(|p| p.conn_id == conn_id && p.revoked)
                            {
                                true => peers.remove(&member),
                                false => None,
                            }
                        };
                        if let Some(peer) = peer {
                            peer.conn.close(0u32.into(), b"removed");
                            inner.emit_room(&r);
                        }
                    });
                }
            }
        }
        match after.status {
            (was, Status::Removed) if was != Status::Removed => {
                // Leave a moment for the event to reach the others through us.
                let (inner, r) = (self.clone(), room.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    // Unless we were let back in meanwhile.
                    if lock(&r.state).status == Status::Removed {
                        inner.stop_network(&r);
                        inner.emit_room(&r);
                    }
                });
            }
            // Back in after a removal: the room goes on the network again.
            // (`start_dialing` does nothing if it never went off it.)
            (Status::Removed, Status::Joined) => self.start_dialing(room),
            _ => {}
        }
        if changed {
            self.emit_room(room);
        }
        if after.trimmed {
            // Messages the interface may be showing are gone.
            self.emit(UiEvent::Resync);
            // And the numbers they had will be used again: what peers were known to hold
            // says nothing about what comes under them now.
            for peer in lock(&room.peers).values_mut() {
                peer.known.clear();
            }
        }
        if from_room {
            *lock(&room.digest) = None;
            if room.signing_key().is_some() {
                // The owner's other devices compare room logs.
                self.broadcast_profile();
            }
        }
    }

    /// Passes new events on to every connected member that is not known to have them.
    fn forward(&self, room: &Room, events: &[SignedEvent], source: Option<DeviceId>) {
        let ignored = lock(&self.ignored).clone();
        let events: Vec<&SignedEvent> = if ignored.is_empty() {
            events.iter().collect()
        } else {
            // What the person does not want to see is not handed round by them either.
            let st = lock(&room.state);
            events
                .iter()
                .filter(|ev| {
                    ev.author.device_in(&room.id).is_none_or(|device| {
                        !(ignored.contains(&st.person_of(&device))
                            || ignored.contains(&st.claimed_of(&device)))
                    })
                })
                .collect()
        };
        for (id, peer) in lock(&room.peers).iter_mut() {
            if Some(*id) == source || peer.revoked {
                continue;
            }
            let mut batch = Vec::new();
            let mut bytes = 0;
            for ev in &events {
                let known = peer.known.entry(ev.author).or_insert(0);
                if ev.seq < *known {
                    continue;
                }
                *known = ev.seq.saturating_add(1);
                bytes += ev.payload.len() + 128;
                batch.push((*ev).clone());
                if bytes >= BATCH_BYTES {
                    peer.send(PeerMsg::Events(std::mem::take(&mut batch)));
                    bytes = 0;
                }
            }
            if !batch.is_empty() {
                peer.send(PeerMsg::Events(batch));
            }
        }
    }

    /// The state a room's stored log comes to. With `repair`, whatever the log shows
    /// that the tables derived from it lack is put back (messages, pictures).
    pub(super) fn replay(
        &self,
        store: &Store,
        room: RoomId,
        status: Status,
        name: String,
        owner: Option<DeviceId>,
        repair: bool,
    ) -> Result<RoomState> {
        let mut st = RoomState::new(status, name, owner);
        let mut failed = None;
        let now = if repair { now_ms() } else { u64::MAX };
        store.each_event(&room, |ev| {
            for effect in st.fold(&ev, now) {
                let Effect::Message(msg) = effect else {
                    continue;
                };
                if !repair || failed.is_some() {
                    continue;
                }
                let done = (|| {
                    if let Some(image) = &msg.image {
                        // Not fetched unasked: it may be from long ago.
                        let have = self.blob_path(&image.hash).exists();
                        let blob = NewBlob {
                            hash: image.hash,
                            size: image.size,
                            have,
                            held: true,
                            posted: false,
                            now: now_ms(),
                        };
                        store.put_blob_ref(&room, blob)?;
                    }
                    store.insert_message(&room, &msg)
                })();
                failed = done.err();
            }
        })?;
        match failed {
            Some(err) => Err(err),
            None => Ok(st),
        }
    }

    pub(super) fn heads(&self, room: &Room) -> Vec<(Author, u64)> {
        lock(&room.state)
            .heads
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect()
    }

    /// The heads to tell a peer about. Where nothing more is wanted of an author it
    /// claims to have everything, so that nothing is sent: the devices of someone being
    /// ignored, a removed member whose log is complete up to where it was cut, and an
    /// author whose next event this version cannot read.
    pub(super) fn have_heads(&self, room: &Room) -> Vec<(Author, u64)> {
        let ignored = lock(&self.ignored).clone();
        let stalled = lock(&room.stalled).clone();
        let st = lock(&room.state);
        let mut heads = st.heads.clone();
        for (device, member) in &st.members {
            if ignored.contains(&member.person)
                || ignored.contains(&st.person_of(device))
                || st.wanted_from(device).is_none()
            {
                heads.insert(device.as_author(), u64::MAX);
            }
        }
        for author in stalled {
            heads.insert(author, u64::MAX);
        }
        heads.into_iter().collect()
    }

    /// Tells every connected member what we hold, so that they send what we lack.
    pub(super) fn send_have(&self, room: &Room) {
        let heads = self.have_heads(room);
        for peer in lock(&room.peers).values() {
            peer.send(PeerMsg::Have {
                heads: heads.clone(),
            });
        }
    }

    /// Catches one peer up, for as long as the connection lasts: each time it says what
    /// it holds (`theirs`), sends everything we have beyond that, a frame at a time as
    /// the connection takes them. The room's own events go first: they are what makes
    /// the rest acceptable.
    pub(super) async fn sync_loop(
        self: Arc<Self>,
        room: Arc<Room>,
        peer: DeviceId,
        mut theirs: watch::Receiver<Vec<(Author, u64)>>,
        tx: mpsc::Sender<PeerMsg>,
        budget: Arc<Budget>,
    ) {
        // Where we last began sending each author from. A peer that reports the same
        // head again did not take what we sent (an older version that cannot read it,
        // most likely): sending it again every minute would cost both ends for nothing.
        let mut tried: HashMap<Author, (u64, Instant)> = HashMap::new();
        while theirs.changed().await.is_ok() {
            // Removed while connected: the connection lives a moment longer so that it
            // hears of that, and gets nothing else.
            if lock(&room.peers).get(&peer).is_some_and(|p| p.revoked) {
                return;
            }
            let wait = lock(&budget.haves).take(1.0);
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
            let reported: HashMap<Author, u64> =
                theirs.borrow_and_update().iter().copied().collect();
            let mut sent = reported.clone();
            loop {
                let mut mine = self.heads(&room);
                mine.sort_by_key(|(author, _)| (!author.is_room(&room.id), *author));
                let mut any = false;
                for (author, head) in mine {
                    let from = sent.get(&author).copied().unwrap_or(0);
                    if from >= head {
                        continue;
                    }
                    if reported.get(&author).copied().unwrap_or(0) == from {
                        match tried.get(&author) {
                            Some((at, when)) if *at == from && when.elapsed() < STUCK_RETRY => {
                                sent.insert(author, head);
                                continue;
                            }
                            _ => {
                                tried.insert(author, (from, Instant::now()));
                            }
                        }
                    }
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
                        let next = last.seq.saturating_add(1);
                        sent.insert(author, next);
                        any = true;
                        let bytes: usize = batch.iter().map(|ev| ev.payload.len()).sum();
                        let wait = lock(&budget.sync_out).take(bytes as f64);
                        if !wait.is_zero() {
                            tokio::time::sleep(wait).await;
                        }
                        if let Some(p) = lock(&room.peers).get_mut(&peer) {
                            let known = p.known.entry(author).or_insert(0);
                            *known = (*known).max(next);
                        }
                        if tx.send(PeerMsg::Events(batch)).await.is_err() {
                            return;
                        }
                    }
                }
                if !any {
                    break;
                }
            }
        }
    }
}

/// How many events are read from the store and put in one frame at most.
const EVENT_BATCH: usize = 100;
/// How long an author a peer did not take is left before being offered again.
const STUCK_RETRY: Duration = Duration::from_secs(600);
/// How long a member's word about what it holds of our own log keeps us from writing.
const OWN_CLAIM_TTL: Duration = Duration::from_secs(30);
/// And how long after that the same device is not heard on it again, unless what it
/// claimed has arrived meanwhile.
const OWN_CLAIM_FORGET: Duration = Duration::from_secs(600);

#[cfg(test)]
mod tests {
    use crate::{parse_room, Config, MemoryLookup, NetMode, Node};

    /// A write the database refuses leaves nothing behind: not in the store, and not in
    /// the state held in memory, which would otherwise have used up a sequence number that
    /// was never written.
    #[tokio::test]
    async fn a_failed_write_leaves_no_trace() {
        let dir = tempfile::tempdir().unwrap();
        let node = Node::spawn(Config {
            data_dir: dir.path().to_path_buf(),
            net: NetMode::Local(MemoryLookup::new()),
            data_saver: false,
            password: None,
        })
        .await
        .unwrap();
        node.set_name("alice").unwrap();
        let view = node.create_room("den").await.unwrap();
        let (id, channel) = (parse_room(&view.id).unwrap(), view.channels[0].id);
        let room = node.0.room(&id).unwrap();
        let texts = || -> Vec<String> {
            let page = node.messages(&id, channel, None, 50).unwrap();
            page.into_iter()
                .filter(|m| m.kind == crate::MessageKind::Text)
                .map(|m| m.text)
                .collect()
        };
        node.send_message(&id, channel, "one").unwrap();
        let seq = || node.0.own_seq(&room).unwrap();
        let before = seq();

        // The event goes in, then its message cannot: the whole write is undone.
        node.0.store.lock().unwrap().break_table("messages");
        assert!(node.send_message(&id, channel, "lost").is_err());
        node.0.store.lock().unwrap().mend_table("messages");
        assert_eq!(seq(), before);
        assert_eq!(texts(), ["one"]);

        // And the next one takes the number the lost one would have had.
        node.send_message(&id, channel, "two").unwrap();
        assert_eq!(seq(), before + 1);
        assert_eq!(texts(), ["one", "two"]);
        node.shutdown().await;
    }

    /// The same for events that came from a peer: none of the batch stays, here or in
    /// memory, and they are taken properly when they come again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_write_of_a_peers_events_leaves_no_trace() {
        let lookup = MemoryLookup::new();
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let mut nodes = Vec::new();
        for (dir, name) in dirs.iter().zip(["alice", "bob"]) {
            let node = Node::spawn(Config {
                data_dir: dir.path().to_path_buf(),
                net: NetMode::Local(lookup.clone()),
                data_saver: false,
                password: None,
            })
            .await
            .unwrap();
            node.set_name(name).unwrap();
            nodes.push(node);
        }
        let (alice, bob) = (&nodes[0], &nodes[1]);
        let view = alice.create_room("den").await.unwrap();
        let (id, channel) = (parse_room(&view.id).unwrap(), view.channels[0].id);
        bob.join_room(&view.invite).await.unwrap();
        let wait = |what: &'static str, cond: &dyn Fn() -> bool| {
            let started = std::time::Instant::now();
            while !cond() {
                assert!(
                    started.elapsed().as_secs() < 30,
                    "timed out waiting for {what}"
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        };
        let texts = |node: &Node| -> Vec<String> {
            let page = node.messages(&id, channel, None, 50).unwrap_or_default();
            page.into_iter()
                .filter(|m| m.kind == crate::MessageKind::Text)
                .map(|m| m.text)
                .collect()
        };
        wait("bob to ask", &|| {
            !alice
                .0
                .room(&id)
                .unwrap()
                .state
                .lock()
                .unwrap()
                .join_requests
                .is_empty()
        });
        alice.approve_join(&id, &bob.id()).await.unwrap();
        alice.send_message(&id, channel, "one").unwrap();
        wait("bob to be in", &|| texts(bob) == ["one"]);
        let room = bob.0.room(&id).unwrap();
        let head = || room.state.lock().unwrap().head(&alice.id().as_author());
        let before = head();

        bob.0.store.lock().unwrap().break_table("messages");
        alice.send_message(&id, channel, "two").unwrap();
        // It arrives, cannot be written, and is not counted as held.
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert_eq!(head(), before);
        bob.0.store.lock().unwrap().mend_table("messages");
        assert_eq!(texts(bob), ["one"]);

        // Bob hung up on the write that failed; once back he is sent it again.
        wait("the message to come again", &|| {
            texts(bob) == ["one", "two"]
        });
        assert_eq!(head(), before + 1);
        for node in nodes {
            node.shutdown().await;
        }
    }
}
