//! One person, several devices: linking, staying in step, and passing on owner actions.

use super::*;

const LINK_CODE_TTL: Duration = Duration::from_secs(600);
/// Wrong codes shown to one offer before it is withdrawn.
const MAX_BAD_CLAIMS: u32 = 5;
const MAX_SIBLINGS: usize = 16;
const MAX_SIBLING_HINTS: usize = 32;
/// Requests, answers and room logs waiting to be written to one of our devices.
const SIBLING_QUEUE: usize = 64;
/// How often a device sends its room log to another of the owner's that disagrees with it.
const ROOM_LOG_EVERY: Duration = Duration::from_secs(30);
/// How long a newly linked device waits for the profile's name before saying it is done.
const NAME_WAIT: Duration = Duration::from_secs(15);

/// A code on offer to a new device.
pub(super) struct Offer {
    token: [u8; 16],
    until: Instant,
    /// Wrong guesses so far.
    bad: u32,
}

/// What `link_start` hands the interface.
#[derive(Debug, Clone, serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LinkOffer {
    /// What the new device has to be given: this device's ID and a one-time token.
    pub code: String,
    /// When it stops working, in milliseconds since 1970.
    #[cfg_attr(test, ts(type = "number"))]
    pub expires: u64,
}

impl Node {
    /// Makes a one-time code that turns a new device into another device of this person.
    /// Valid for ten minutes, or until a new one is made.
    pub fn link_start(&self) -> Result<LinkOffer> {
        let inner = &self.0;
        inner.require_name()?;
        ensure!(
            lock(&inner.known_siblings).len() + 1 < MAX_DEVICES,
            "this profile already has {MAX_DEVICES} devices"
        );
        let token: [u8; 16] = rand::random();
        *lock(&inner.link_offer) = Some(Offer {
            token,
            until: Instant::now() + LINK_CODE_TTL,
            bad: 0,
        });
        Ok(LinkOffer {
            code: inner.link_code(&token),
            expires: now_ms() + LINK_CODE_TTL.as_millis() as u64,
        })
    }

    /// Withdraws a code. Only that one: a dialog that closes late does not take a newer
    /// code with it. With no code named, whatever is on offer.
    pub fn link_cancel(&self, code: Option<&str>) {
        let mut offer = lock(&self.0.link_offer);
        let named = offer.as_ref().is_some_and(|o| {
            code.is_none_or(|code| {
                same_token(
                    code.trim().as_bytes(),
                    self.0.link_code(&o.token).as_bytes(),
                )
            })
        });
        if named {
            *offer = None;
        }
    }

    /// Makes this device another device of the person whose device showed `code`. Their name
    /// and chatrooms follow.
    pub async fn link_join(&self, code: &str) -> Result<()> {
        let inner = &self.0;
        // Capitals too: that is how the code is drawn as a QR code.
        let code = code.trim().to_ascii_lowercase();
        let parsed = (code.len() == 96 && code.is_ascii())
            .then(|| {
                Some((
                    parse_device(&code[..64]).ok()?,
                    from_hex::<16>(&code[64..])?,
                ))
            })
            .flatten();
        let (peer, token) = parsed.context("that is not a valid device code")?;
        ensure!(peer != inner.me, "that code was made on this device");
        ensure!(
            inner.person().is_device(&inner.me) && lock(&inner.known_siblings).is_empty(),
            "this device is already linked to a profile"
        );
        ensure!(
            lock(&inner.rooms).is_empty(),
            "leave the chatrooms on this device first: linking replaces its profile"
        );
        let conn = timeout(
            CONNECT_TIMEOUT,
            inner.endpoint.connect(peer.key(), ALPN_LINK),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
        .context("could not reach the other device. Is Tincan open on it?")?;
        let reply = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(&mut send, &LinkMsg::Claim { token }).await?;
            LinkMsg::decode(&read_frame_bytes(&mut recv).await?)
        })
        .await
        .context("the other device did not answer")??;
        conn.close(0u32.into(), b"done");
        let LinkMsg::Grant { profile } = reply else {
            bail!("that code has expired or was already used. Make a new one on the other device");
        };
        let profile_key = SecretKey::from_bytes(&profile.0);
        {
            let store = lock(&inner.store);
            // The key, and everything that gives way to it, or none of it.
            store.atomic(|| {
                store.secret_set(keys::PROFILE, &profile.0)?;
                // Whatever this device called itself or once left gives way to the profile.
                store.kv_set_u64(keys::NAME_TS, 0)?;
                store.clear_profile_rooms()
            })?;
        }
        inner.name_ts.store(0, Ordering::Relaxed);
        *lock(&inner.identity) = Identity::new(profile_key, inner.me);
        // The name arrives over the connection the two devices now keep with each other.
        let named = inner.name_changed.notified();
        tokio::pin!(named);
        named.as_mut().enable();
        inner.learn_sibling(peer);
        if inner.name_ts.load(Ordering::Relaxed) == 0 {
            let _ = timeout(NAME_WAIT, named).await;
        }
        inner.emit(UiEvent::Profile {
            me: inner.profile(),
        });
        Ok(())
    }
}

impl Inner {
    fn link_code(&self, token: &[u8; 16]) -> String {
        format!("{}{}", self.me, to_hex(token))
    }

    pub(super) fn profile_state(&self) -> ProfileState {
        let mut devices: Vec<DeviceId> = lock(&self.known_siblings).iter().copied().collect();
        devices.push(self.me);
        let rooms: Vec<Arc<Room>> = lock(&self.rooms).values().cloned().collect();
        // Each lock let go before the next is taken: a guard made inside the struct below
        // would be held to the end of it.
        let name = lock(&self.name).clone();
        let joined = lock(&self.store).profile_rooms().unwrap_or_default();
        ProfileState {
            name: name.map(|name| (name, self.name_ts.load(Ordering::Relaxed))),
            rooms: joined,
            devices,
            keys: rooms
                .iter()
                .filter_map(|r| Some((r.id, SecretBytes(r.signing_key()?.to_bytes()))))
                .collect(),
            requests: rooms
                .iter()
                .filter(|r| r.signing_key().is_some())
                .map(|r| {
                    let st = lock(&r.state);
                    (r.id, st.join_requests.clone())
                })
                .filter(|(_, list)| !list.is_empty())
                .collect(),
            gates: rooms
                .iter()
                .filter(|r| r.secret.is_some())
                .map(|r| (r.id, *lock(&r.invite), r.accepting.load(Ordering::Relaxed)))
                .collect(),
            declined: rooms
                .iter()
                .filter(|r| r.signing_key().is_some())
                .map(|r| {
                    let (cleared, who) = self.declined_state(&r.id);
                    (r.id, cleared, who)
                })
                .filter(|(_, cleared, who)| *cleared > 0 || !who.is_empty())
                .collect(),
            hosting: rooms
                .iter()
                .filter(|r| r.key_copy.get().is_some() && lock(&r.router).is_some())
                .map(|r| r.id)
                .collect(),
            logs: rooms
                .iter()
                .filter(|r| r.signing_key().is_some())
                .map(|r| {
                    let head = lock(&r.state).head(&r.id.as_author());
                    let (count, digest) = self.room_digest(r, head);
                    (r.id, count, digest)
                })
                .collect(),
            old: false,
        }
    }

    /// When a room's list of people turned away was last emptied, and who is on it since.
    pub(super) fn declined_state(&self, room: &RoomId) -> (u64, Declined) {
        let store = lock(&self.store);
        let cleared = store.kv_u64(&keys::declined_cleared(room)).unwrap_or(0);
        (cleared, store.declined_since(room).unwrap_or_default())
    }

    /// Tells the person's other devices how things stand here. Each connection's writer
    /// builds the message when it gets to it, so a burst of changes costs one.
    pub(super) fn broadcast_profile(&self) {
        for sibling in lock(&self.siblings).values() {
            sibling.stale.notify_one();
        }
    }

    /// Notes a device that a room claims is this person's, to be tried. It is remembered as
    /// one of ours (`learn_sibling`) only when a connection to it has proved that.
    pub(super) fn hint_sibling(&self, device: DeviceId) {
        if device == self.me || lock(&self.known_siblings).contains(&device) {
            return;
        }
        let mut hints = lock(&self.sibling_hints);
        if hints.len() < MAX_SIBLING_HINTS && hints.insert(device) {
            self.profile_poke.notify_one();
        }
    }

    /// Remembers another device of this person. True if it was new.
    pub(super) fn learn_sibling(&self, device: DeviceId) -> bool {
        if device == self.me {
            return false;
        }
        {
            let mut known = lock(&self.known_siblings);
            if known.len() >= MAX_SIBLINGS || !known.insert(device) {
                return false;
            }
        }
        if let Err(err) = lock(&self.store).add_sibling(&device) {
            warn!("failed to save linked device: {err:#}");
        }
        self.emit(UiEvent::Profile { me: self.profile() });
        self.profile_poke.notify_one();
        true
    }

    /// Keeps a connection to each of the person's other devices that can be reached.
    pub(super) async fn profile_loop(self: Arc<Self>) {
        loop {
            let mut targets = lock(&self.known_siblings).clone();
            targets.extend(lock(&self.sibling_hints).iter().copied());
            for id in lock(&self.siblings).keys() {
                targets.remove(id);
            }
            let now = Instant::now();
            for target in targets {
                let ready = lock(&self.sibling_backoff).ready(&target, now);
                if !ready || !lock(&self.sibling_dialing).insert(target) {
                    continue;
                }
                let inner = self.clone();
                self.spawn_task(async move {
                    let res = inner.dial_sibling(target).await;
                    lock(&inner.sibling_dialing).remove(&target);
                    match res {
                        // It was connected for a while: start afresh.
                        Ok(()) => lock(&inner.sibling_backoff).clear(&target),
                        Err(err) => {
                            debug!(peer = %target.fmt_short(), "could not reach own device: {err:#}");
                            lock(&inner.sibling_backoff).failed(target);
                            // A hint that leads nowhere is let go: a room's owner can
                            // name any device as ours.
                            lock(&inner.sibling_hints).remove(&target);
                        }
                    }
                    inner.profile_poke.notify_one();
                });
            }
            tokio::select! {
                _ = tokio::time::sleep(DIAL_TICK) => {}
                _ = self.profile_poke.notified() => {
                    // Not in a spin, should something keep poking.
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }

    /// Whether the other end of a connection is a device of the same person as this one.
    pub(super) fn check_sibling(&self, peer: &DeviceId, hello: &LinkMsg) -> Result<()> {
        let LinkMsg::Hello { cert } = hello else {
            bail!("expected hello");
        };
        let person = self.person();
        // The person's first device is its own proof.
        if person.is_device(peer) {
            return Ok(());
        }
        let cert = cert.as_ref().context("no device certificate")?;
        cert.verify(peer)?;
        ensure!(cert.person == person, "a device of someone else");
        Ok(())
    }

    pub(super) async fn dial_sibling(self: &Arc<Self>, peer: DeviceId) -> Result<()> {
        let conn = timeout(
            CONNECT_TIMEOUT,
            self.endpoint.connect(peer.key(), ALPN_LINK),
        )
        .await
        .context("timed out")??;
        let cert = lock(&self.identity).cert.clone();
        let (send, recv, hello) = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(&mut send, &LinkMsg::Hello { cert }).await?;
            let hello = LinkMsg::decode(&read_frame_bytes(&mut recv).await?)?;
            anyhow::Ok((send, recv, hello))
        })
        .await
        .context("handshake timed out")??;
        if let Err(err) = self.check_sibling(&peer, &hello) {
            conn.close(1u32.into(), b"not mine");
            return Err(err);
        }
        self.run_sibling(conn, send, recv, peer, true).await;
        Ok(())
    }

    /// The other end of both uses of the link protocol: a new device presenting a code, or
    /// one of ours connecting to stay in step.
    pub(super) async fn accept_link(self: &Arc<Self>, conn: Connection) -> Result<()> {
        let peer = DeviceId::from_key(conn.remote_id());
        let starting = self.begin_handshake(peer)?;
        let (mut send, recv, first) = timeout(HANDSHAKE_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            let first = LinkMsg::decode(&read_frame_bytes(&mut recv).await?)?;
            anyhow::Ok((send, recv, first))
        })
        .await
        .context("handshake timed out")??;
        drop(starting);
        if let LinkMsg::Claim { token } = first {
            // The token is taken out before anything is sent: good for one device only,
            // and two that show it at the same moment cannot both be answered.
            let granted = {
                let mut offer = lock(&self.link_offer);
                match offer.take() {
                    Some(o) if Instant::now() >= o.until => None,
                    Some(o) if same_token(&o.token, &token) && peer != self.me => Some(o.token),
                    Some(mut o) => {
                        // A wrong guess. A few are a mistyped code; more is someone trying.
                        o.bad += 1;
                        if o.bad < MAX_BAD_CLAIMS {
                            *offer = Some(o);
                        }
                        None
                    }
                    None => None,
                }
            };
            match granted {
                None => write_frame(&mut send, &LinkMsg::Refused).await?,
                Some(token) => {
                    let profile = SecretBytes(lock(&self.identity).profile.to_bytes());
                    write_frame(&mut send, &LinkMsg::Grant { profile }).await?;
                    self.learn_sibling(peer);
                    self.emit(UiEvent::LinkDone {
                        code: self.link_code(&token),
                    });
                }
            }
            let _ = send.finish();
            let _ = timeout(Duration::from_secs(10), conn.closed()).await;
            return Ok(());
        }
        self.check_sibling(&peer, &first)?;
        let cert = lock(&self.identity).cert.clone();
        write_frame(&mut send, &LinkMsg::Hello { cert }).await?;
        self.run_sibling(conn, send, recv, peer, false).await;
        Ok(())
    }

    /// Runs a connection to another of this person's devices until it ends.
    pub(super) async fn run_sibling(
        self: &Arc<Self>,
        conn: Connection,
        mut send: SendStream,
        mut recv: RecvStream,
        peer: DeviceId,
        we_dialed: bool,
    ) {
        let conn_id = self.conn_ids.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::channel::<LinkMsg>(SIBLING_QUEUE);
        let stale = Arc::new(Notify::new());
        {
            // As with room members: of two simultaneous connections, both ends keep the one
            // opened by the smaller id.
            let mut siblings = lock(&self.siblings);
            if let Some(old) = siblings.get(&peer) {
                if loses_tie(&self.me, &peer, we_dialed, old.we_dialed) {
                    conn.close(0u32.into(), b"duplicate");
                    return;
                }
                old.conn.close(0u32.into(), b"duplicate");
            }
            siblings.insert(
                peer,
                Sibling {
                    conn_id,
                    conn: conn.clone(),
                    tx: tx.clone(),
                    stale: stale.clone(),
                    we_dialed,
                    modern: false,
                    keys: HashSet::new(),
                    hosting: HashSet::new(),
                },
            );
        }
        self.learn_sibling(peer);
        lock(&self.sibling_hints).remove(&peer);
        lock(&self.sibling_backoff).clear(&peer);
        debug!(me = %self.me.fmt_short(), peer = %peer.fmt_short(), "own device connected");
        // How things stand here goes first, and again whenever it has changed.
        stale.notify_one();
        let writer = {
            let inner = self.clone();
            tokio::spawn(async move {
                loop {
                    let msg = tokio::select! {
                        biased;
                        msg = rx.recv() => match msg {
                            Some(msg) => msg,
                            None => break,
                        },
                        _ = stale.notified() => LinkMsg::State(inner.profile_state()),
                    };
                    if write_frame(&mut send, &msg).await.is_err() {
                        break;
                    }
                }
            })
        };
        while let Ok(bytes) = read_frame_bytes(&mut recv).await {
            match LinkMsg::decode(&bytes) {
                Ok(LinkMsg::State(state)) => {
                    if let Some(sibling) = lock(&self.siblings)
                        .get_mut(&peer)
                        .filter(|s| s.conn_id == conn_id)
                    {
                        sibling.modern = !state.old;
                        sibling.keys = state.keys.iter().map(|(room, _)| *room).collect();
                        sibling.hosting = state.hosting.iter().copied().collect();
                    }
                    for id in &state.hosting {
                        if let Some(room) = lock(&self.rooms).get(id) {
                            room.stood_in.store(true, Ordering::Relaxed);
                        }
                    }
                    if let Err(err) = self.merge_profile(peer, state).await {
                        warn!("failed to take on changes from another device: {err:#}");
                    }
                }
                Ok(LinkMsg::Do { id, room, cmd }) => {
                    // Done here or not at all: passing it on again could go round in circles.
                    let room = lock(&self.rooms).get(&room).cloned();
                    let done = match room {
                        Some(room) => self.owner_local(&room, cmd),
                        None => Err(anyhow!("your other device is not in this chatroom")),
                    };
                    let error = done.err().map(|err| format!("{err:#}"));
                    // A device that takes nothing for this long is not there.
                    let sent =
                        timeout(HANDSHAKE_TIMEOUT, tx.send(LinkMsg::Done { id, error })).await;
                    if !matches!(sent, Ok(Ok(()))) {
                        break;
                    }
                }
                Ok(LinkMsg::RoomLog { room, events }) => {
                    let Some(room) = lock(&self.rooms).get(&room).cloned() else {
                        continue;
                    };
                    // Anything that differs from what we hold comes to light here.
                    let events = events
                        .into_iter()
                        .filter(|ev| ev.author.is_room(&room.id))
                        .collect();
                    if let Err(err) = self.apply_batch(&room, events, Some(peer)) {
                        warn!("could not take in a room log: {err:#}");
                    }
                }
                Ok(LinkMsg::Done { id, error }) => {
                    if let Some(waiting) = lock(&self.relays).remove(&id) {
                        let _ = waiting.send(error);
                    }
                }
                _ => break,
            }
        }
        writer.abort();
        conn.close(0u32.into(), b"bye");
        let gone = {
            let mut siblings = lock(&self.siblings);
            match siblings.get(&peer).is_some_and(|s| s.conn_id == conn_id) {
                true => siblings.remove(&peer).is_some(),
                false => false,
            }
        };
        if gone {
            // What it was holding for the owner is unknown from here on: a request it
            // was asked is not shown as waiting when nobody may be there to answer it.
            let rooms: Vec<Arc<Room>> = lock(&self.rooms).values().cloned().collect();
            for room in rooms {
                if lock(&room.remote_requests).remove(&peer).is_some() {
                    self.emit_room(&room);
                }
            }
        }
    }

    /// Takes on whatever another of our devices knows more recently: the name, the list of
    /// devices, and which rooms the person is in.
    pub(super) async fn merge_profile(
        self: &Arc<Self>,
        from: DeviceId,
        theirs: ProfileState,
    ) -> Result<()> {
        let mut changed = false;
        for device in theirs.devices.into_iter().take(MAX_SIBLINGS) {
            changed |= self.learn_sibling(device);
        }
        if let Some((name, ts)) = theirs.name {
            let mine = (
                self.name_ts.load(Ordering::Relaxed),
                lock(&self.name).clone().unwrap_or_default(),
            );
            if check_name(&name).is_ok() && (ts, name.clone()) > mine {
                self.adopt_name(name, ts)?;
                changed = true;
            }
        }
        let mine: HashMap<RoomId, (u64, bool)> = lock(&self.store)
            .profile_rooms()?
            .into_iter()
            .map(|(room, joined, ts)| (room, (ts, joined)))
            .collect();
        for (id, joined, ts) in theirs.rooms.into_iter().take(1024) {
            if mine.get(&id).is_some_and(|known| *known >= (ts, joined)) {
                continue;
            }
            changed = true;
            let existing = lock(&self.rooms).get(&id).cloned();
            if !joined && existing.as_ref().is_some_and(|r| r.secret.is_some()) {
                // The room lives on this device, and leaving it elsewhere does not delete
                // it. Say so, and the other device comes back.
                lock(&self.store).put_profile_room(&id, true, ts.saturating_add(1))?;
                continue;
            }
            lock(&self.store).put_profile_room(&id, joined, ts)?;
            let status = existing.map(|r| lock(&r.state).status);
            match (joined, status) {
                (true, None) => {
                    self.start_join(id).await?;
                }
                (true, Some(Status::Denied | Status::Removed)) => {
                    self.forget_room(&id).await?;
                    self.start_join(id).await?;
                }
                (false, Some(_)) => self.forget_room(&id).await?,
                _ => {}
            }
        }
        // The keys of the person's own chatrooms, for the ones this device is in.
        for (id, key) in theirs.keys.into_iter().take(1024) {
            let key = SecretKey::from_bytes(&key.0);
            let Some(room) = lock(&self.rooms).get(&id).cloned() else {
                continue;
            };
            if RoomId::from_key(key.public()) != id || room.signing_key().is_some() {
                continue;
            }
            lock(&self.store).secret_set(&keys::room_key(&id), &key.to_bytes())?;
            let _ = room.key_copy.set(key);
            // Now the others can count on this device to sign.
            changed = true;
        }
        // Who is waiting to get in, as far as the sending device has been asked.
        let rooms: Vec<Arc<Room>> = lock(&self.rooms).values().cloned().collect();
        for room in &rooms {
            let waiting: Vec<JoinAsk> = theirs
                .requests
                .iter()
                .find(|(id, _)| *id == room.id)
                .map(|(_, list)| list.iter().take(join::MAX_JOIN_REQUESTS).cloned().collect())
                .unwrap_or_default();
            let differs = {
                let mut remote = lock(&room.remote_requests);
                let differs = remote.get(&from).map_or(&[][..], |l| &l[..]) != &waiting[..];
                match waiting.is_empty() {
                    true => remote.remove(&from),
                    false => remote.insert(from, waiting),
                };
                differs
            };
            if differs {
                self.emit_room(room);
            }
        }
        // The invite code and whether requests are taken, from the device the room was
        // made on to those that may stand in for it.
        for (id, token, accepting) in theirs.gates.into_iter().take(1024) {
            let Some(room) = rooms.iter().find(|r| r.id == id) else {
                continue;
            };
            if room.secret.is_some() || room.signing_key().is_none() {
                continue;
            }
            let was = (*lock(&room.invite), room.accepting.load(Ordering::Relaxed));
            if was == (token, accepting) {
                continue;
            }
            self.set_invite(room, token)?;
            self.store_accepting(room, accepting)?;
            self.emit_room(room);
        }
        // Room logs that are as long as ours and not the same: each sends the other its own,
        // and what differs is found and repaired (`room_dup`).
        for (id, count, digest) in theirs.logs.into_iter().take(1024) {
            let Some(room) = rooms.iter().find(|r| r.id == id) else {
                continue;
            };
            if room.signing_key().is_none() || count > lock(&room.state).head(&id.as_author()) {
                continue;
            }
            if self.room_digest(room, count) == (count, digest) {
                continue;
            }
            {
                let mut sent = lock(&room.log_sent);
                if sent
                    .get(&from)
                    .is_some_and(|at| at.elapsed() < ROOM_LOG_EVERY)
                {
                    continue;
                }
                sent.insert(from, Instant::now());
            }
            let Some(tx) = lock(&self.siblings).get(&from).map(|s| s.tx.clone()) else {
                continue;
            };
            let mut batches = Vec::new();
            let mut batch = Vec::new();
            let mut bytes = 0;
            lock(&self.store).each_room_event(&id, 0, count, |ev| {
                bytes += ev.payload.len() + 128;
                batch.push(ev);
                if bytes >= BATCH_BYTES {
                    batches.push(std::mem::take(&mut batch));
                    bytes = 0;
                }
            })?;
            if !batch.is_empty() {
                batches.push(batch);
            }
            // As fast as the other device reads them, and no faster; and not from here,
            // which is where its messages are read: two devices each waiting to send the
            // other a long log, neither reading, would wait for ever.
            self.spawn_task(async move {
                for events in batches {
                    if tx
                        .send(LinkMsg::RoomLog { room: id, events })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
        // Who has been turned away, so that every device of the owner turns them away.
        for (id, cleared, who) in theirs.declined.into_iter().take(1024) {
            let Some(room) = rooms.iter().find(|r| r.id == id) else {
                continue;
            };
            if room.signing_key().is_none() {
                continue;
            }
            let (mine, _) = self.declined_state(&id);
            let cleared = cleared.max(mine);
            let mut differs = false;
            if cleared > mine {
                let left: HashSet<Asker> = {
                    let store = lock(&self.store);
                    store.atomic(|| {
                        store.clear_declined_upto(&id, cleared)?;
                        store.kv_set_u64(&keys::declined_cleared(&id), cleared)
                    })?;
                    store.declined(&id)?.into_iter().collect()
                };
                *lock(&room.declined) = left;
                differs = true;
            }
            for (who, ts) in who.into_iter().take(4096) {
                if ts <= cleared || lock(&room.declined).contains(&who) {
                    continue;
                }
                lock(&self.store).add_declined(&id, &who, ts)?;
                lock(&room.declined).insert(who);
                differs = true;
                // Anyone of theirs waiting here has their answer.
                let waiting: Vec<DeviceId> = lock(&room.state)
                    .join_requests
                    .iter()
                    .filter(|r| r.requester.as_asker() == who || r.person.as_asker() == who)
                    .map(|r| r.requester)
                    .collect();
                for requester in waiting {
                    self.close_request(room, &requester, JoinReply::Denied)?;
                }
            }
            if differs {
                self.emit_room(room);
                changed = true;
            }
        }
        if changed {
            self.broadcast_profile();
        }
        Ok(())
    }
}
