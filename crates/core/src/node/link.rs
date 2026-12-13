//! One person, several devices: linking, staying in step, and passing on owner actions.

use super::*;

impl Node {
    /// Makes a one-time code that turns a new device into another device of this person.
    /// Valid for ten minutes, or until a new one is made.
    pub fn link_start(&self) -> Result<String> {
        let inner = &self.0;
        inner.require_name()?;
        ensure!(
            lock(&inner.known_siblings).len() + 1 < MAX_DEVICES,
            "this profile already has {MAX_DEVICES} devices"
        );
        let token: [u8; 16] = rand::random();
        *lock(&inner.link_token) = Some((token, Instant::now() + LINK_CODE_TTL));
        Ok(format!("{}{}", inner.me, to_hex(&token)))
    }

    pub fn link_cancel(&self) {
        *lock(&self.0.link_token) = None;
    }

    /// Makes this device another device of the person whose device showed `code`. Their name
    /// and chatrooms follow.
    pub async fn link_join(&self, code: &str) -> Result<()> {
        let inner = &self.0;
        // Capitals too: that is how the code is drawn as a QR code.
        let code = code.trim().to_ascii_lowercase();
        let parsed = (code.len() == 96 && code.is_ascii())
            .then(|| Some((code[..64].parse::<PublicKey>().ok()?, from_hex::<16>(&code[64..])?)))
            .flatten();
        let (peer, token) = parsed.context("that is not a valid device code")?;
        ensure!(peer != inner.me, "that code was made on this device");
        ensure!(
            inner.person() == inner.me && lock(&inner.known_siblings).is_empty(),
            "this device is already linked to a profile"
        );
        ensure!(
            lock(&inner.rooms).is_empty(),
            "leave the chatrooms on this device first: linking replaces its profile"
        );
        let conn = timeout(CONNECT_TIMEOUT, inner.endpoint.connect(peer, ALPN_LINK))
            .await
            .ok()
            .and_then(|r| r.ok())
            .context("could not reach the other device. Is Tincan open on it?")?;
        let reply = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(&mut send, &LinkMsg::Claim { token }).await?;
            anyhow::Ok(read_frame::<LinkMsg>(&mut recv).await?)
        })
        .await
        .context("the other device did not answer")??;
        conn.close(0u32.into(), b"done");
        let LinkMsg::Grant { profile } = reply else {
            bail!("that code has expired or was already used. Make a new one on the other device");
        };
        {
            let store = lock(&inner.store);
            store.secret_set("profile", &profile)?;
            // Whatever this device called itself or once left gives way to the profile.
            store.kv_set("name_ts", &0u64.to_le_bytes())?;
            store.clear_profile_rooms()?;
        }
        inner.name_ts.store(0, Ordering::Relaxed);
        *lock(&inner.identity) = Identity::new(SecretKey::from_bytes(&profile), inner.me);
        inner.learn_sibling(peer);
        // The name arrives over the connection the two devices now keep with each other.
        for _ in 0..150 {
            if inner.name_ts.load(Ordering::Relaxed) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = inner.ui.send(UiEvent::Profile {
            me: inner.profile(),
        });
        Ok(())
    }
}

impl Inner {
    pub(super) fn profile_state(&self) -> ProfileState {
        let mut devices: Vec<PublicKey> = lock(&self.known_siblings).iter().copied().collect();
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
                .filter_map(|r| Some((r.id, r.signing_key()?.to_bytes())))
                .collect(),
            requests: rooms
                .iter()
                .filter(|r| r.signing_key().is_some())
                .map(|r| {
                    let st = lock(&r.state);
                    (r.id, st.join_requests.iter().map(ask).collect::<Vec<_>>())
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
                    let head = lock(&r.state).head(&r.id);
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
        let cleared = store
            .kv_get(&format!("declined_cleared:{room}"))
            .ok()
            .flatten()
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
            .map_or(0, u64::from_le_bytes);
        (cleared, store.declined_since(room).unwrap_or_default())
    }

    /// Tells the person's other devices how things stand here.
    pub(super) fn broadcast_profile(&self) {
        let siblings = lock(&self.siblings);
        if siblings.is_empty() {
            return;
        }
        let state = self.profile_state();
        for sibling in siblings.values() {
            let _ = sibling.tx.send(LinkMsg::State(state.clone()));
        }
    }

    /// Notes a device that a room claims is this person's, to be tried. It is remembered as
    /// one of ours (`learn_sibling`) only when a connection to it has proved that.
    pub(super) fn hint_sibling(&self, device: PublicKey) {
        if device == self.me || lock(&self.known_siblings).contains(&device) {
            return;
        }
        let mut hints = lock(&self.sibling_hints);
        if hints.len() < MAX_SIBLING_HINTS && hints.insert(device) {
            self.profile_poke.notify_one();
        }
    }

    /// Remembers another device of this person. True if it was new.
    pub(super) fn learn_sibling(&self, device: PublicKey) -> bool {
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
        let _ = self.ui.send(UiEvent::Profile { me: self.profile() });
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
                let ready = lock(&self.sibling_backoff)
                    .get(&target)
                    .is_none_or(|(_, at)| *at <= now);
                if !ready || !lock(&self.sibling_dialing).insert(target) {
                    continue;
                }
                let inner = self.clone();
                tokio::spawn(async move {
                    let res = inner.dial_sibling(target).await;
                    lock(&inner.sibling_dialing).remove(&target);
                    let mut backoff = lock(&inner.sibling_backoff);
                    match res {
                        // It was connected for a while: start afresh.
                        Ok(()) => {
                            backoff.remove(&target);
                        }
                        Err(err) => {
                            debug!(peer = %target.fmt_short(), "could not reach own device: {err:#}");
                            let entry = backoff.entry(target).or_insert((0, Instant::now()));
                            entry.0 = (entry.0 + 1).min(4);
                            entry.1 = Instant::now() + Duration::from_secs(4 << entry.0);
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
    pub(super) fn check_sibling(&self, peer: &PublicKey, hello: &LinkMsg) -> Result<()> {
        let LinkMsg::Hello { cert } = hello else {
            bail!("expected hello");
        };
        let person = self.person();
        if *peer == person {
            return Ok(());
        }
        let cert = cert.as_ref().context("no device certificate")?;
        cert.verify(peer)?;
        ensure!(cert.person == person, "a device of someone else");
        Ok(())
    }

    pub(super) async fn dial_sibling(self: &Arc<Self>, peer: PublicKey) -> Result<()> {
        let conn = timeout(CONNECT_TIMEOUT, self.endpoint.connect(peer, ALPN_LINK))
            .await
            .context("timed out")??;
        let cert = lock(&self.identity).cert.clone();
        let (send, recv, hello) = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(&mut send, &LinkMsg::Hello { cert }).await?;
            let hello: LinkMsg = read_frame(&mut recv).await?;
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
        let peer = conn.remote_id();
        let starting = self.begin_handshake(peer)?;
        let (mut send, recv, first) = timeout(HANDSHAKE_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            let first: LinkMsg = read_frame(&mut recv).await?;
            anyhow::Ok((send, recv, first))
        })
        .await
        .context("handshake timed out")??;
        drop(starting);
        if let LinkMsg::Claim { token } = first {
            let granted = {
                let mut offer = lock(&self.link_token);
                let ok = offer.is_some_and(|(t, until)| t == token && Instant::now() < until);
                if ok {
                    // Good for one device only.
                    *offer = None;
                }
                ok
            };
            if !granted || peer == self.me {
                write_frame(&mut send, &LinkMsg::Refused).await?;
            } else {
                let profile = lock(&self.identity).profile.to_bytes();
                write_frame(&mut send, &LinkMsg::Grant { profile }).await?;
                self.learn_sibling(peer);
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
        peer: PublicKey,
        we_dialed: bool,
    ) {
        let conn_id = self.conn_ids.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::unbounded_channel::<LinkMsg>();
        {
            // As with room members: of two simultaneous connections, both ends keep the one
            // opened by the smaller id.
            let mut siblings = lock(&self.siblings);
            if let Some(old) = siblings.get(&peer) {
                let dialer = |we: bool| if we { self.me } else { peer };
                if dialer(we_dialed) > dialer(old.we_dialed) {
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
                    we_dialed,
                    modern: false,
                    keys: HashSet::new(),
                    hosting: HashSet::new(),
                },
            );
        }
        self.learn_sibling(peer);
        lock(&self.sibling_hints).remove(&peer);
        lock(&self.sibling_backoff).remove(&peer);
        debug!(me = %self.me.fmt_short(), peer = %peer.fmt_short(), "own device connected");
        let _ = tx.send(LinkMsg::State(self.profile_state()));
        let writer = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if write_frame(&mut send, &msg).await.is_err() {
                    break;
                }
            }
        });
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
                    let _ = tx.send(LinkMsg::Done { id, error });
                }
                Ok(LinkMsg::RoomLog { room, events }) => {
                    let Some(room) = lock(&self.rooms).get(&room).cloned() else {
                        continue;
                    };
                    for ev in events {
                        if ev.author == room.id {
                            // Anything that differs from what we hold comes to light here.
                            let _ = self.apply(&room, ev, Some(peer));
                        }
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
        let mut siblings = lock(&self.siblings);
        if siblings.get(&peer).is_some_and(|s| s.conn_id == conn_id) {
            siblings.remove(&peer);
        }
    }

    /// Takes on whatever another of our devices knows more recently: the name, the list of
    /// devices, and which rooms the person is in.
    pub(super) async fn merge_profile(self: &Arc<Self>, from: PublicKey, theirs: ProfileState) -> Result<()> {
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
                lock(&self.store).put_profile_room(&id, true, ts + 1)?;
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
            let key = SecretKey::from_bytes(&key);
            let Some(room) = lock(&self.rooms).get(&id).cloned() else {
                continue;
            };
            if key.public() != id || room.signing_key().is_some() {
                continue;
            }
            lock(&self.store).secret_set(&format!("roomkey:{id}"), &key.to_bytes())?;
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
                .map(|(_, list)| list.iter().take(MAX_JOIN_REQUESTS).cloned().collect())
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
            {
                let store = lock(&self.store);
                let key = format!("closed:{id}");
                match accepting {
                    true => store.kv_delete(&key)?,
                    false => store.kv_set(&key, &[1])?,
                }
            }
            room.accepting.store(accepting, Ordering::Relaxed);
            self.emit_room(room);
        }
        // Room logs that are as long as ours and not the same: each sends the other its own,
        // and what differs is found and repaired (`room_dup`).
        for (id, count, digest) in theirs.logs.into_iter().take(1024) {
            let Some(room) = rooms.iter().find(|r| r.id == id) else {
                continue;
            };
            if room.signing_key().is_none() || count > lock(&room.state).head(&id) {
                continue;
            }
            if self.room_digest(room, count) == (count, digest) {
                continue;
            }
            {
                let mut sent = lock(&room.log_sent);
                if sent.get(&from).is_some_and(|at| at.elapsed() < ROOM_LOG_EVERY) {
                    continue;
                }
                sent.insert(from, Instant::now());
            }
            let events = lock(&self.store).events_from(&id, &id, 0, 100_000)?;
            let Some(tx) = lock(&self.siblings).get(&from).map(|s| s.tx.clone()) else {
                continue;
            };
            let mut batch = Vec::new();
            let mut bytes = 0;
            for ev in events.into_iter().filter(|ev| ev.seq < count) {
                bytes += ev.payload.len() + 128;
                batch.push(ev);
                if bytes >= BATCH_BYTES {
                    let events = std::mem::take(&mut batch);
                    let _ = tx.send(LinkMsg::RoomLog { room: id, events });
                    bytes = 0;
                }
            }
            if !batch.is_empty() {
                let _ = tx.send(LinkMsg::RoomLog { room: id, events: batch });
            }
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
                let left: HashSet<PublicKey> = {
                    let store = lock(&self.store);
                    store.clear_declined_upto(&id, cleared)?;
                    store.kv_set(&format!("declined_cleared:{id}"), &cleared.to_le_bytes())?;
                    store.declined(&id)?.into_iter().collect()
                };
                *lock(&room.declined) = left;
                differs = true;
            }
            for (person, ts) in who.into_iter().take(4096) {
                if ts <= cleared || lock(&room.declined).contains(&person) {
                    continue;
                }
                lock(&self.store).add_declined(&id, &person, ts)?;
                lock(&room.declined).insert(person);
                differs = true;
                // Anyone of theirs waiting here has their answer.
                let waiting: Vec<PublicKey> = lock(&room.state)
                    .join_requests
                    .iter()
                    .filter(|r| r.requester == person || r.person == person)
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
