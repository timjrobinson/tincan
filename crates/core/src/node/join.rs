//! Asking to join a room, and the owner's end of being asked.

use super::*;

const JOIN_RETRY: Duration = Duration::from_secs(8);
/// How many requests a room keeps for its owner to answer.
pub(super) const MAX_JOIN_REQUESTS: usize = 20;
/// A join request nobody answered is dropped after a week.
pub(super) const JOIN_REQUEST_TTL: u64 = 7 * 24 * 60 * 60 * 1000;
/// Join requests kept open, waiting for the owner, per room and per requester.
const MAX_JOIN_WAITERS: usize = 64;
const MAX_JOIN_WAITERS_EACH: usize = 2;

impl Inner {
    /// Starts asking to get into a room we know only by its id.
    pub(super) async fn start_join(self: &Arc<Self>, id: RoomId) -> Result<Arc<Room>> {
        let row = RoomRow {
            id,
            secret: None,
            name: "Joining…".into(),
            status: Status::Pending,
            owner: None,
            my_admit: None,
        };
        {
            let store = lock(&self.store);
            store.atomic(|| {
                store.put_room(&row, now_ms())?;
                // This device may have been in the room before, under the same key.
                store.kv_set(&keys::fresh(&id), &[1])?;
                // Nothing to go over: there is no log yet.
                store.kv_set_u64(&keys::projection(&id), u64::MAX)
            })?;
        }
        let room = self.load_room(row).await?;
        self.emit_room(&room);
        Ok(room)
    }

    /// Owner side of a join request arriving on the room's endpoint.
    pub(super) async fn accept_join(
        self: &Arc<Self>,
        room: &Arc<Room>,
        conn: Connection,
    ) -> Result<()> {
        let requester = DeviceId::from_key(conn.remote_id());
        let starting = self.begin_handshake(requester)?;
        let (mut send, req) = timeout(HANDSHAKE_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            let req = JoinRequest::decode(&read_frame_bytes(&mut recv).await?)?;
            anyhow::Ok((send, req))
        })
        .await
        .context("handshake timed out")??;
        drop(starting);
        ensure!(!room.is_closed(), "this chatroom has been left");
        // What cannot be seen in a name is left out before the owner is shown it.
        let name = clean_name(&req.name)?;
        let person = match &req.cert {
            Some(cert) => {
                cert.verify(&requester)?;
                cert.person
            }
            // No certificate: the device is all there is of the person.
            None => PersonId::of_first_device(requester),
        };
        self.expire_requests(room);

        let (tx, mut rx) = mpsc::unbounded_channel();
        // Another device of someone who is already here needs no decision from the owner.
        // Nor does the device whose key is the person's, when a linked device of theirs
        // is in: only the holder of that key could have signed the other's certificate.
        let known = {
            let st = lock(&room.state);
            let proven = st
                .devices_of(&person)
                .iter()
                .any(|d| st.person_of(d) == person);
            !st.is_active(&requester)
                && st.person_active(&person)
                && (!person.is_device(&requester) || proven)
                && st.devices_of(&person).len() < MAX_DEVICES
        };
        if known {
            let _owner = lock(&room.owner_lock);
            let still = {
                let st = lock(&room.state);
                !st.is_active(&requester) && st.devices_of(&person).len() < MAX_DEVICES
            };
            if still {
                self.admit(room, requester, person, name.clone())?;
            }
            // It will want to connect to us next.
            *lock(&room.awake_until) = Instant::now() + DOZE_LINGER;
            room.poke.notify_one();
        }
        let mut waiting = false;
        let mut fresh = false;
        let first = {
            let mut st = lock(&room.state);
            let room_name = st.name.clone();
            if st.is_active(&requester) {
                // Already in, perhaps on a fresh install: hand the proof over again.
                match st.admits.get(&requester).cloned() {
                    Some(admit) => JoinReply::Approved {
                        admit,
                        owner: self.me,
                        room_name,
                    },
                    None => JoinReply::Denied,
                }
            } else {
                let asked = st.join_requests.iter().any(|r| r.requester == requester);
                // Another device of someone already waiting goes with their request.
                let vouched = req.cert.is_some()
                    && st
                        .join_requests
                        .iter()
                        .any(|r| r.person == person && r.requester != requester);
                let declined = {
                    let declined = lock(&room.declined);
                    declined.contains(&requester.as_asker())
                        || declined.contains(&person.as_asker())
                };
                let has_code = lock(&room.invite).is_none_or(|token| {
                    req.token.is_some_and(|theirs| same_token(&theirs, &token))
                });
                let open = room.accepting.load(Ordering::Relaxed);
                if declined {
                    // The owner has answered this one. They are not asked again.
                    JoinReply::Denied
                } else if !asked && !vouched && !has_code && req.cert.is_some() {
                    // A linked device hears of the room from the person's other devices,
                    // without the code. It gets no answer and keeps trying; it is let in
                    // once the person is.
                    bail!("a linked device without the invite code");
                } else if !(asked || vouched || has_code && open) {
                    // No current code, or a room that is not taking requests.
                    JoinReply::Denied
                } else {
                    let row = JoinAsk {
                        requester,
                        person,
                        name,
                        ts: now_ms(),
                    };
                    // A full list gives up its oldest request: whoever is still asking
                    // asks again within seconds, and whoever is not makes way.
                    let evicted = (!asked && st.join_requests.len() >= MAX_JOIN_REQUESTS)
                        .then(|| {
                            st.join_requests
                                .iter()
                                .min_by_key(|r| r.ts)
                                .map(|r| r.requester)
                        })
                        .flatten();
                    {
                        let store = lock(&self.store);
                        store.atomic(|| {
                            if let Some(old) = &evicted {
                                store.delete_join_request(&room.id, old)?;
                            }
                            store.put_join_request(&room.id, &row)
                        })?;
                    }
                    if let Some(old) = evicted {
                        st.join_requests.retain(|r| r.requester != old);
                        lock(&room.waiters).remove(&old);
                    }
                    match st
                        .join_requests
                        .iter_mut()
                        .find(|r| r.requester == requester)
                    {
                        Some(r) => {
                            r.name = row.name;
                            r.person = row.person;
                            // Still interested: this is what keeps it from lapsing.
                            r.ts = row.ts;
                        }
                        None => {
                            st.join_requests.push(row);
                            fresh = true;
                        }
                    }
                    let mut waiters = lock(&room.waiters);
                    for list in waiters.values_mut() {
                        list.retain(|w: &mpsc::UnboundedSender<JoinReply>| !w.is_closed());
                    }
                    let total: usize = waiters.values().map(|list| list.len()).sum();
                    let list = waiters.entry(requester).or_default();
                    // Only so many are kept open for an answer. The rest hear it the next
                    // time they ask, which is every few seconds.
                    if total < MAX_JOIN_WAITERS && list.len() < MAX_JOIN_WAITERS_EACH {
                        list.push(tx);
                        waiting = true;
                    }
                    JoinReply::Info { room_name }
                }
            }
        };
        write_frame(&mut send, &first).await?;
        if matches!(first, JoinReply::Info { .. }) {
            self.emit_room(room);
        }
        if fresh {
            // The person's other devices show it too.
            self.broadcast_profile();
        }
        if waiting {
            tokio::select! {
                reply = rx.recv() => {
                    if let Some(reply) = reply {
                        write_frame(&mut send, &reply).await?;
                    }
                }
                _ = conn.closed() => return Ok(()),
            }
        }
        let _ = send.finish();
        let _ = timeout(Duration::from_secs(10), conn.closed()).await;
        Ok(())
    }

    /// Drops join requests whose sender stopped asking a week ago.
    pub(super) fn expire_requests(&self, room: &Room) {
        let cutoff = now_ms().saturating_sub(JOIN_REQUEST_TTL);
        let stale: Vec<DeviceId> = {
            let mut st = lock(&room.state);
            let waiters = lock(&room.waiters);
            let live = |id: &DeviceId| {
                waiters
                    .get(id)
                    .is_some_and(|list| list.iter().any(|w| !w.is_closed()))
            };
            let stale: Vec<DeviceId> = st
                .join_requests
                .iter()
                .filter(|r| r.ts < cutoff && !live(&r.requester))
                .map(|r| r.requester)
                .collect();
            st.join_requests.retain(|r| !stale.contains(&r.requester));
            stale
        };
        if stale.is_empty() {
            return;
        }
        for requester in &stale {
            if let Err(err) = lock(&self.store).delete_join_request(&room.id, requester) {
                warn!("failed to drop an old join request: {err:#}");
            }
        }
        self.emit_room(room);
        self.broadcast_profile();
    }

    /// Settles a join request: forgets it and answers anyone still waiting on it.
    pub(super) fn close_request(
        &self,
        room: &Room,
        requester: &DeviceId,
        reply: JoinReply,
    ) -> Result<()> {
        lock(&self.store).delete_join_request(&room.id, requester)?;
        lock(&room.state)
            .join_requests
            .retain(|r| r.requester != *requester);
        for waiter in lock(&room.waiters).remove(requester).unwrap_or_default() {
            let _ = waiter.send(reply.clone());
        }
        self.emit_room(room);
        self.broadcast_profile();
        Ok(())
    }

    /// Joiner side: keeps knocking on the room's endpoint until the owner answers.
    pub(super) async fn join_loop(self: Arc<Self>, room: Arc<Room>) {
        loop {
            match self.try_join(&room).await {
                Ok(()) => return,
                Err(err) => debug!(room = %room.id.fmt_short(), "join attempt failed: {err:#}"),
            }
            tokio::time::sleep(JOIN_RETRY).await;
        }
    }

    pub(super) async fn try_join(self: &Arc<Self>, room: &Arc<Room>) -> Result<()> {
        let name = self.require_name()?;
        ensure!(!room.is_closed(), "this chatroom has been left");
        let conn = timeout(
            CONNECT_TIMEOUT,
            self.endpoint.connect(room.id.key(), ALPN_JOIN),
        )
        .await
        .context("timed out")??;
        let (mut send, mut recv) = conn.open_bi().await?;
        let cert = lock(&self.identity).cert.clone();
        let token = *lock(&room.invite);
        write_frame(&mut send, &JoinRequest { name, cert, token }).await?;
        loop {
            let reply: JoinReply = read_frame(&mut recv).await?;
            debug!(me = %self.me.fmt_short(), ?reply, "join reply");
            let done = match reply {
                JoinReply::Info { room_name } => {
                    if check_name(&room_name).is_ok() {
                        lock(&room.state).name = shown_name(&room_name);
                    }
                    false
                }
                JoinReply::Approved {
                    admit,
                    owner,
                    room_name,
                } => {
                    admit.verify_admit(&room.id, &self.me)?;
                    {
                        let mut st = lock(&room.state);
                        st.status = Status::Joined;
                        st.owner = Some(owner);
                        if check_name(&room_name).is_ok() {
                            st.name = shown_name(&room_name);
                        }
                        st.admits.insert(self.me, admit);
                    }
                    // Stored before anything is started on the strength of it.
                    self.persist_room(room)?;
                    self.start_dialing(room);
                    true
                }
                JoinReply::Denied => {
                    lock(&room.state).status = Status::Denied;
                    true
                }
            };
            self.persist_room(room)?;
            self.emit_room(room);
            if done {
                conn.close(0u32.into(), b"done");
                return Ok(());
            }
        }
    }
}
