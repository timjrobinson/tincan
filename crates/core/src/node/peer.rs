//! Member connections: who to dial, the handshake, and the life of one connection.

use super::*;

/// How long after connecting each further member is asked what we lack, and the longest.
const FIRST_HAVE_STAGGER: Duration = Duration::from_millis(1500);
const FIRST_HAVE_LATEST: Duration = Duration::from_secs(8);
/// How long a room joined afresh counts as having its history still to fetch.
const NEW_HERE: Duration = Duration::from_secs(120);

impl Inner {
    /// Whether a room should be on the network. Always, unless data saver is on: then only
    /// while it is being looked at or talked in, or for a short while now and then.
    pub(super) fn awake(&self, room: &Room) -> bool {
        if !lock(&self.settings).data_saver {
            return true;
        }
        *lock(&self.focus) == Some(room.id)
            || lock(&self.voice).channel_in(&room.id).is_some()
            || Instant::now() < *lock(&room.awake_until)
    }

    /// Whether one more member connection can be taken on. When there are as many as the
    /// settings allow, the one held longest is dropped for it: that peer has had time to
    /// find others, while the newcomer may know nobody but us, as someone who has just
    /// joined knows only the owner. None is dropped that is younger than `PEER_MIN_AGE`,
    /// so connections cannot be made to churn.
    pub(super) fn make_room_for(&self, room: &Room, peer: &DeviceId) -> bool {
        let max = self.policy().peers_max;
        let mine = lock(&self.known_siblings).clone();
        let mates = self.voice_mates(room);
        // Never dropped, and always let in: our own other devices, and anyone in our
        // voice channel.
        let keep = |id: &DeviceId| mine.contains(id) || mates.contains(id);
        let mut peers = lock(&room.peers);
        if peers.len() < max || peers.contains_key(peer) || keep(peer) {
            return true;
        }
        let oldest = peers
            .iter()
            .filter(|(id, p)| !keep(id) && p.since.elapsed() >= PEER_MIN_AGE)
            .min_by_key(|(_, p)| p.since)
            .map(|(id, _)| *id);
        match oldest.and_then(|id| peers.remove(&id)) {
            Some(old) => {
                old.conn.close(0u32.into(), b"making room");
                true
            }
            None => false,
        }
    }

    /// Puts a room we are a member of on the network.
    pub(super) fn start_dialing(self: &Arc<Self>, room: &Arc<Room>) {
        // For a device admitted before certificates were posted.
        self.publish_cert(room);
        // Once: let back in a moment after being removed, the loops are still running.
        if room.on_network.swap(true, Ordering::Relaxed) {
            return;
        }
        let (inner, r) = (self.clone(), room.clone());
        room.spawn(async move { inner.dial_loop(r).await });
        room.spawn(self.clone().blob_loop(room.clone()));
    }

    pub(super) async fn dial_loop(self: Arc<Self>, room: Arc<Room>) {
        let mut tick = 0u32;
        loop {
            let policy = self.policy();
            if self.awake(&room) {
                *lock(&room.last_awake) = Some(Instant::now());
            } else if lock(&room.last_awake).is_none_or(|at| at.elapsed() >= DOZE_WAKE_EVERY) {
                // Data saver: time for a room nobody is looking at to check in.
                *lock(&room.last_awake) = Some(Instant::now());
                *lock(&room.awake_until) = Instant::now() + DOZE_WAKE_FOR;
            } else {
                let peers: Vec<Peer> = lock(&room.peers).drain().map(|(_, p)| p).collect();
                if !peers.is_empty() {
                    for peer in peers {
                        peer.conn.close(0u32.into(), b"asleep");
                    }
                    self.emit_room(&room);
                }
                tokio::select! {
                    _ = tokio::time::sleep(DIAL_TICK) => {}
                    _ = room.poke.notified() => {}
                }
                continue;
            }

            let (mut targets, owner): (HashSet<DeviceId>, Option<DeviceId>) = {
                let st = lock(&room.state);
                (
                    st.members
                        .iter()
                        .filter(|(_, m)| m.active)
                        .map(|(id, _)| *id)
                        .chain(st.owner)
                        .collect(),
                    st.owner,
                )
            };
            targets.remove(&self.me);
            // With more devices in the room than that, not everyone connects to everyone:
            // each keeps a handful of connections and events travel on through them.
            let large = targets.len() > policy.peers_want;
            let connected: HashSet<DeviceId> = lock(&room.peers).keys().copied().collect();
            let mut slots = match large {
                true => policy
                    .peers_want
                    .saturating_sub(connected.len() + lock(&room.dialing).len()),
                false => usize::MAX,
            };
            let voice_mates = self.voice_mates(&room);
            let mut order: Vec<DeviceId> = targets
                .into_iter()
                .filter(|id| !connected.contains(id))
                .collect();
            if large {
                // Our own devices, then a different pick of the others each time. With no
                // connection at all the owner comes first: it is sure to know everyone.
                let mine = lock(&self.known_siblings).clone();
                let alone = connected.is_empty();
                order.sort_by_cached_key(|id| {
                    (
                        !(alone && Some(*id) == owner),
                        !mine.contains(id),
                        rand::random::<u32>(),
                    )
                });
            }
            let now = Instant::now();
            for target in order {
                // Voice goes directly, so those in our channel are dialled whatever else.
                let must = voice_mates.contains(&target);
                if slots == 0 && !must {
                    continue;
                }
                let ready = lock(&room.dial_backoff).ready(&target, now);
                if !ready || !lock(&room.dialing).insert(target) {
                    continue;
                }
                if !must {
                    slots = slots.saturating_sub(1);
                }
                let (inner, r) = (self.clone(), room.clone());
                room.spawn(async move {
                    let started = Instant::now();
                    let res = inner.dial_peer(&r, target).await;
                    // Here only if it never became a connection: `run_peer` takes it out
                    // of the list itself once it has.
                    lock(&r.dialing).remove(&target);
                    let connected = lock(&r.peers).contains_key(&target);
                    let mut backoff = lock(&r.dial_backoff);
                    if connected || started.elapsed() > Duration::from_secs(60) {
                        backoff.clear(&target);
                    } else {
                        if let Err(err) = res {
                            debug!(me = %inner.me.fmt_short(), peer = %target.fmt_short(), "dial failed: {err:#}");
                        }
                        backoff.failed(target);
                    }
                });
            }
            // Occasionally compare notes with everyone, in case a forwarded event got lost.
            tick += 1;
            if tick.is_multiple_of(policy.have_ticks) {
                self.send_have(&room);
            }
            // Voice presence that reaches people through others has to be kept fresh, and
            // forgotten when it is not.
            if large && lock(&self.voice).channel_in(&room.id).is_some() {
                self.send_presence(&room);
            }
            let lapsed = {
                let mut seen = lock(&room.voice_seen);
                let mut lapsed = false;
                for entry in seen.values_mut() {
                    if entry.channel.is_some() && entry.live().is_none() {
                        entry.channel = None;
                        lapsed = true;
                    }
                }
                lapsed
            };
            if lapsed {
                self.emit_room(&room);
            }
            tokio::select! {
                _ = tokio::time::sleep(DIAL_TICK) => {}
                _ = room.poke.notified() => {}
            }
        }
    }

    pub(super) fn my_admit(&self, room: &Room) -> Result<SignedEvent> {
        lock(&room.state)
            .admits
            .get(&self.me)
            .cloned()
            .context("no proof of membership for this room")
    }

    /// Whether the other end of a connection has shown it belongs to the room.
    pub(super) fn check_hello(&self, room: &Room, peer: &DeviceId, hello: &PeerMsg) -> Result<()> {
        let PeerMsg::Hello { room: id, admit } = hello else {
            bail!("expected hello");
        };
        ensure!(*id == room.id, "hello for a different room");
        ensure!(!room.is_closed(), "this room has been left");
        ensure!(self.awake(room), "this room is resting to save data");
        admit.verify_admit(&room.id, peer)?;
        let st = lock(&room.state);
        ensure!(st.status == Status::Joined, "not in this room ourselves");
        // An admission older than what we have seen of the room's log only counts if the
        // member has not been removed since. A newer one we simply have not synced yet.
        if admit.seq < st.head(&room.id.as_author()) && !st.is_active(peer) {
            return Err(anyhow::Error::new(Revoked));
        }
        Ok(())
    }

    pub(super) async fn dial_peer(
        self: &Arc<Self>,
        room: &Arc<Room>,
        peer: DeviceId,
    ) -> Result<()> {
        let admit = self.my_admit(room)?;
        let conn = timeout(
            CONNECT_TIMEOUT,
            self.endpoint.connect(peer.key(), ALPN_PEER),
        )
        .await
        .context("timed out")??;
        let hello = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(
                &mut send,
                &PeerMsg::Hello {
                    room: room.id,
                    admit,
                },
            )
            .await?;
            let hello = PeerMsg::decode(&read_frame_bytes(&mut recv).await?)?;
            anyhow::Ok((send, recv, hello))
        })
        .await
        .context("handshake timed out")
        .and_then(|done| done);
        let (send, recv, hello) = match hello {
            Ok(v) => v,
            Err(err) => {
                conn.close(1u32.into(), b"handshake failed");
                return Err(err);
            }
        };
        if let Err(err) = self.check_hello(room, &peer, &hello) {
            conn.close(1u32.into(), b"not a member");
            return Err(err);
        }
        self.run_peer(room, conn, send, recv, peer, true).await;
        Ok(())
    }

    pub(super) async fn accept_peer(self: &Arc<Self>, conn: Connection) -> Result<()> {
        let peer = DeviceId::from_key(conn.remote_id());
        let starting = self.begin_handshake(peer)?;
        let (mut send, recv, hello) = timeout(HANDSHAKE_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            let hello = PeerMsg::decode(&read_frame_bytes(&mut recv).await?)?;
            anyhow::Ok((send, recv, hello))
        })
        .await
        .context("handshake timed out")??;
        let PeerMsg::Hello {
            room: id,
            admit: theirs,
        } = &hello
        else {
            bail!("expected hello");
        };
        let room = lock(&self.rooms).get(id).cloned().context("unknown room")?;
        if let Err(err) = self.check_hello(&room, &peer, &hello) {
            if err.is::<Revoked>() {
                self.tell_removed(&room, peer, theirs.seq, &mut send).await;
            }
            return Err(err);
        }
        ensure!(
            self.make_room_for(&room, &peer),
            "enough connections already"
        );
        let admit = self.my_admit(&room)?;
        write_frame(
            &mut send,
            &PeerMsg::Hello {
                room: room.id,
                admit,
            },
        )
        .await?;
        drop(starting);
        self.run_peer(&room, conn, send, recv, peer, false).await;
        Ok(())
    }

    /// Someone who has been removed is knocking, with an admission from before. They may
    /// not know: they were offline when it happened, and nobody connects to them now.
    /// They are sent the room's own events since their admission, which include the
    /// removal, and then hung up on. Not at every knock: once in a while per device.
    async fn tell_removed(
        &self,
        room: &Room,
        peer: DeviceId,
        admitted_at: u64,
        send: &mut SendStream,
    ) {
        {
            let mut told = lock(&room.told_removed);
            told.retain(|_, at| at.elapsed() < TELL_REMOVED_EVERY);
            if told.len() >= 64 || told.contains_key(&peer) {
                return;
            }
            told.insert(peer, Instant::now());
        }
        let Ok(admit) = self.my_admit(room) else {
            return;
        };
        let events = {
            let store = lock(&self.store);
            store.events_from(
                &room.id,
                &room.id.as_author(),
                admitted_at,
                TELL_REMOVED_EVENTS,
            )
        };
        let Ok(events) = events else { return };
        let _ = timeout(HANDSHAKE_TIMEOUT, async {
            write_frame(
                send,
                &PeerMsg::Hello {
                    room: room.id,
                    admit,
                },
            )
            .await?;
            let mut batch = Vec::new();
            let mut bytes = 0;
            for ev in events {
                bytes += ev.payload.len() + 128;
                batch.push(ev);
                if bytes >= BATCH_BYTES {
                    write_frame(send, &PeerMsg::Events(std::mem::take(&mut batch))).await?;
                    bytes = 0;
                }
            }
            if !batch.is_empty() {
                write_frame(send, &PeerMsg::Events(batch)).await?;
            }
            send.finish()?;
            // Until they have read it: closing first would cut it short.
            let _ = send.stopped().await;
            anyhow::Ok(())
        })
        .await;
    }

    /// Runs an authenticated member connection until it ends.
    pub(super) async fn run_peer(
        self: &Arc<Self>,
        room: &Arc<Room>,
        conn: Connection,
        mut send: SendStream,
        mut recv: RecvStream,
        peer: DeviceId,
        we_dialed: bool,
    ) {
        let conn_id = self.conn_ids.fetch_add(1, Ordering::Relaxed);
        let policy = self.policy();
        let budget = room.budget(&peer, &policy);
        let (tx, mut rx) = mpsc::channel::<PeerMsg>(PEER_QUEUE);
        // Catching the peer up has a queue of its own: it fills only as fast as the
        // connection empties it, and new events do not wait behind it.
        let (sync_tx, mut sync_rx) = mpsc::channel::<PeerMsg>(2);
        {
            // Both sides may have dialled at once. Each keeps the connection opened by
            // whichever of the two has the smaller id, so they agree on the survivor.
            let mut peers = lock(&room.peers);
            if room.is_closed() {
                conn.close(0u32.into(), b"leaving");
                return;
            }
            if let Some(old) = peers.get(&peer) {
                if loses_tie(&self.me, &peer, we_dialed, old.we_dialed) {
                    conn.close(0u32.into(), b"duplicate");
                    return;
                }
                old.conn.close(0u32.into(), b"duplicate");
            }
            peers.insert(
                peer,
                Peer {
                    conn_id,
                    conn: conn.clone(),
                    tx: tx.clone(),
                    we_dialed,
                    voice: None,
                    muted: false,
                    stream: None,
                    budget: budget.clone(),
                    known: HashMap::new(),
                    revoked: false,
                    since: Instant::now(),
                },
            );
        }
        // A connection now, not an attempt: it no longer takes one of the places kept
        // for attempts.
        lock(&room.dialing).remove(&peer);
        lock(&room.dial_backoff).clear(&peer);
        debug!(me = %self.me.fmt_short(), peer = %peer.fmt_short(), we_dialed, "peer connected");
        // Members are asked at once for what we lack. Except by a device new to the room:
        // it asks the first it reaches, and the others a little later, by which time
        // much is here. It would otherwise be sent the whole history by every member at
        // the same moment.
        let others = lock(&room.peers).len().saturating_sub(1) as u32;
        let new_here = room.new_since.is_some_and(|at| at.elapsed() < NEW_HERE);
        if others == 0 || !new_here {
            let _ = tx.try_send(PeerMsg::Have {
                heads: self.have_heads(room),
            });
        } else {
            let (inner, r, tx) = (self.clone(), room.clone(), tx.clone());
            room.spawn(async move {
                tokio::time::sleep((FIRST_HAVE_STAGGER * others).min(FIRST_HAVE_LATEST)).await;
                let _ = tx.try_send(PeerMsg::Have {
                    heads: inner.have_heads(&r),
                });
            });
        }
        if let Some(msg) = self.voice_msg(room) {
            let _ = tx.try_send(msg);
        }
        self.emit_room(room);
        // Someone new to ask for images we are missing.
        room.blob_poke.notify_one();

        let writer = tokio::spawn(async move {
            loop {
                let msg = tokio::select! {
                    biased;
                    msg = rx.recv() => msg,
                    msg = sync_rx.recv() => msg,
                };
                let Some(msg) = msg else { break };
                if write_frame(&mut send, &msg).await.is_err() {
                    break;
                }
            }
        });
        let datagrams = {
            let (inner, r, conn) = (self.clone(), room.clone(), conn.clone());
            tokio::spawn(async move {
                while let Ok(data) = conn.read_datagram().await {
                    inner.on_datagram(&r, peer, data);
                }
            })
        };
        let streams = tokio::spawn(self.clone().serve_streams(
            room.clone(),
            conn.clone(),
            peer,
            conn_id,
            budget.clone(),
            policy.serve_parallel,
        ));
        // One task catches the peer up for as long as the connection lasts, starting
        // again from whatever it last said it holds.
        let (theirs_tx, theirs_rx) = watch::channel(Vec::new());
        let sync = tokio::spawn(self.clone().sync_loop(
            room.clone(),
            peer,
            theirs_rx,
            sync_tx,
            budget.clone(),
        ));

        let mut last_gap_request: Option<Instant> = None;
        loop {
            let Ok(msg) = read_frame_bytes(&mut recv)
                .await
                .and_then(|b| PeerMsg::decode(&b))
            else {
                break;
            };
            match msg {
                PeerMsg::Hello { .. } => break,
                PeerMsg::Have { heads } => {
                    if heads.len() > MAX_HEADS {
                        break;
                    }
                    if let Some(p) = lock(&room.peers)
                        .get_mut(&peer)
                        .filter(|p| p.conn_id == conn_id)
                    {
                        // "Everything" means it wants nothing of that author for now
                        // (ignored, or written by a version it cannot read), not that
                        // it holds what they write next.
                        for (author, head) in heads.iter().filter(|(_, head)| *head != u64::MAX) {
                            let known = p.known.entry(*author).or_insert(0);
                            *known = (*known).max(*head);
                        }
                    }
                    self.note_own_claim(room, peer, &heads);
                    let _ = theirs_tx.send(heads);
                }
                PeerMsg::Events(events) => {
                    let count = events.len();
                    let bytes: usize = events.iter().map(|ev| ev.payload.len()).sum();
                    if let Some(p) = lock(&room.peers)
                        .get_mut(&peer)
                        .filter(|p| p.conn_id == conn_id)
                    {
                        for ev in &events {
                            let known = p.known.entry(ev.author).or_insert(0);
                            *known = (*known).max(ev.seq.saturating_add(1));
                        }
                    }
                    let fresh;
                    let gap = match self.apply_batch(room, events, Some(peer)) {
                        Ok(outcome) => {
                            fresh = outcome.new;
                            outcome.gap
                        }
                        Err(err) => {
                            warn!("could not take in events: {err:#}");
                            break;
                        }
                    };
                    if gap
                        && last_gap_request.is_none_or(|at| at.elapsed() > Duration::from_secs(2))
                    {
                        last_gap_request = Some(Instant::now());
                        let _ = tx.try_send(PeerMsg::Have {
                            heads: self.have_heads(room),
                        });
                    }
                    // What we already had costs little: several peers catching a new
                    // device up send much of the same.
                    let cost = fresh as f64 + (count - fresh.min(count)) as f64 / 10.0;
                    let wait = lock(&budget.events_in)
                        .take(cost)
                        .max(lock(&budget.bytes_in).take(bytes as f64));
                    if !wait.is_zero() {
                        // All of it: capped short, a frame packed with small events
                        // would buy many times the rate.
                        tokio::time::sleep(wait.min(Duration::from_secs(600))).await;
                    }
                }
                PeerMsg::Voice {
                    channel,
                    muted,
                    stream,
                } => {
                    let wait = lock(&budget.voice_changes).take(1.0);
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                    // Only a voice channel of this room: anything else is nowhere.
                    let channel = channel.filter(|c| lock(&room.state).is_voice_channel(*c));
                    if let Some(p) = lock(&room.peers).get_mut(&peer) {
                        if p.conn_id == conn_id {
                            p.voice = channel;
                            p.muted = muted;
                            p.stream = stream
                                .filter(|_| channel.is_some())
                                .map(|title| clean_label(&title, MAX_STREAM_TITLE));
                        }
                    }
                    // Our screen is for those in the channel with us.
                    if lock(&self.voice).channel_in(&room.id) != channel || channel.is_none() {
                        self.drop_viewer(peer, conn_id);
                    }
                    self.emit_room(room);
                }
            }
        }

        debug!(me = %self.me.fmt_short(), peer = %peer.fmt_short(), "peer disconnected");
        sync.abort();
        writer.abort();
        datagrams.abort();
        streams.abort();
        conn.close(0u32.into(), b"bye");
        let removed = {
            let mut peers = lock(&room.peers);
            if peers.get(&peer).is_some_and(|p| p.conn_id == conn_id) {
                peers.remove(&peer);
                true
            } else {
                false
            }
        };
        if removed {
            self.drop_viewer(peer, conn_id);
            self.emit_room(room);
            // A place has come free.
            room.poke.notify_one();
        }
    }

    /// Further streams on a member connection are requests: for an image, or to watch
    /// our screen. Only so many images are sent at once, and only so many bytes: the
    /// rest wait unopened, or are told to look elsewhere.
    async fn serve_streams(
        self: Arc<Self>,
        room: Arc<Room>,
        conn: Connection,
        peer: DeviceId,
        conn_id: u64,
        budget: Arc<Budget>,
        parallel: usize,
    ) {
        let slots = Arc::new(Semaphore::new(parallel));
        // Requests being read, whatever they turn out to be for.
        let reading = Arc::new(Semaphore::new(parallel + 2));
        loop {
            let Ok(pending) = reading.clone().acquire_owned().await else {
                break;
            };
            let Ok((send, mut recv)) = conn.accept_bi().await else {
                break;
            };
            let (inner, room, budget, slots) =
                (self.clone(), room.clone(), budget.clone(), slots.clone());
            tokio::spawn(async move {
                let Ok(Ok(request)) = timeout(HANDSHAKE_TIMEOUT, read_frame_bytes(&mut recv)).await
                else {
                    return;
                };
                let trusted = lock(&room.peers)
                    .get(&peer)
                    .is_some_and(|p| p.conn_id == conn_id && !p.revoked);
                if !trusted {
                    return;
                }
                if request == WATCH_REQUEST {
                    // Lasts as long as they watch: it holds no place that an image needs.
                    drop(pending);
                    if !lock(&budget.watches).try_take(1.0) {
                        return;
                    }
                    if let Err(err) = inner.serve_watch(&room, peer, conn_id, send, recv).await {
                        debug!("stopped sending video: {err:#}");
                    }
                    return;
                }
                let Ok(_slot) = slots.acquire_owned().await else {
                    return;
                };
                if let Err(err) = inner.serve_blob(&room, &request, send, &budget).await {
                    debug!("image request failed: {err:#}");
                }
                drop(pending);
            });
        }
    }
}

/// The other end's admission is from before a removal that we know of.
#[derive(Debug)]
pub(super) struct Revoked;

impl std::fmt::Display for Revoked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("peer is no longer a member")
    }
}

impl std::error::Error for Revoked {}

/// New events waiting to be written to one peer. One that falls this far behind is
/// disconnected, and catches up from the log when it is back.
const PEER_QUEUE: usize = 512;
/// The most authors a peer may list in one `Have`.
const MAX_HEADS: usize = 4096;
const TELL_REMOVED_EVERY: Duration = Duration::from_secs(600);
const TELL_REMOVED_EVENTS: usize = 512;
