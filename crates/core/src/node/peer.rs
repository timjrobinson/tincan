//! Member connections: who to dial, the handshake, and the life of one connection.

use super::*;

impl Inner {
    /// Whether a room should be on the network. Always, unless data saver is on: then only
    /// while it is being looked at or talked in, or for a short while now and then.
    pub(super) fn awake(&self, room: &Room) -> bool {
        if !lock(&self.settings).data_saver {
            return true;
        }
        *lock(&self.focus) == Some(room.id)
            || lock(&self.voice).at.is_some_and(|(r, _)| r == room.id)
            || Instant::now() < *lock(&room.awake_until)
    }

    /// Whether one more member connection can be taken on. When there are as many as the
    /// settings allow, the one held longest is dropped for it: that peer has had time to
    /// find others, while the newcomer may know nobody but us, as someone who has just
    /// joined knows only the owner. None is dropped that is younger than `PEER_MIN_AGE`,
    /// so connections cannot be made to churn.
    pub(super) fn make_room_for(&self, room: &Room, peer: &PublicKey) -> bool {
        let max = self.policy().peers_max;
        let mine = lock(&self.known_siblings).clone();
        let mates = self.voice_mates(room);
        // Never counted or dropped: our own other devices, and anyone in our voice channel.
        let keep = |id: &PublicKey| mine.contains(id) || mates.contains(id);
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

    pub(super) fn start_dialing(self: &Arc<Self>, room: &Arc<Room>) {
        // For a device admitted before certificates were posted.
        self.publish_cert(room);
        let (inner, r) = (self.clone(), room.clone());
        let task = tokio::spawn(async move { inner.dial_loop(r).await });
        lock(&room.tasks).push(task.abort_handle());
        let task = tokio::spawn(self.clone().blob_loop(room.clone()));
        lock(&room.tasks).push(task.abort_handle());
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

            let (mut targets, owner): (HashSet<PublicKey>, Option<PublicKey>) = {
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
            let connected: HashSet<PublicKey> = lock(&room.peers).keys().copied().collect();
            let mut slots = match large {
                true => policy
                    .peers_want
                    .saturating_sub(connected.len() + lock(&room.dialing).len()),
                false => usize::MAX,
            };
            let voice_mates = self.voice_mates(&room);
            let mut order: Vec<PublicKey> = targets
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
                let ready = lock(&room.dial_backoff)
                    .get(&target)
                    .is_none_or(|(_, at)| *at <= now);
                if !ready || !lock(&room.dialing).insert(target) {
                    continue;
                }
                if !must {
                    slots = slots.saturating_sub(1);
                }
                let (inner, r) = (self.clone(), room.clone());
                tokio::spawn(async move {
                    let started = Instant::now();
                    let res = inner.dial_peer(&r, target).await;
                    lock(&r.dialing).remove(&target);
                    let connected = lock(&r.peers).contains_key(&target);
                    let mut backoff = lock(&r.dial_backoff);
                    if connected || started.elapsed() > Duration::from_secs(60) {
                        backoff.remove(&target);
                    } else {
                        if let Err(err) = res {
                            debug!(me = %inner.me.fmt_short(), peer = %target.fmt_short(), "dial failed: {err:#}");
                        }
                        let entry = backoff.entry(target).or_insert((0, Instant::now()));
                        entry.0 = (entry.0 + 1).min(4);
                        entry.1 = Instant::now() + Duration::from_secs(4 << entry.0);
                    }
                });
            }
            // Occasionally compare notes with everyone, in case a forwarded event got lost.
            tick += 1;
            if tick.is_multiple_of(policy.have_ticks) {
                let heads = self.have_heads(&room);
                for peer in lock(&room.peers).values() {
                    peer.send(PeerMsg::Have {
                        heads: heads.clone(),
                    });
                }
            }
            // Voice presence that reaches people through others has to be kept fresh, and
            // forgotten when it is not.
            if large && lock(&self.voice).at.is_some_and(|(r, _)| r == room.id) {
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
    pub(super) fn check_hello(&self, room: &Room, peer: &PublicKey, hello: &PeerMsg) -> Result<()> {
        let PeerMsg::Hello { room: id, admit } = hello else {
            bail!("expected hello");
        };
        ensure!(*id == room.id, "hello for a different room");
        ensure!(self.awake(room), "this room is resting to save data");
        admit.verify_admit(&room.id, peer)?;
        let st = lock(&room.state);
        ensure!(st.status == Status::Joined, "not in this room ourselves");
        // An admission older than what we have seen of the room's log only counts if the
        // member has not been removed since. A newer one we simply have not synced yet.
        ensure!(
            admit.seq >= st.head(&room.id) || st.is_active(peer),
            "peer is no longer a member"
        );
        Ok(())
    }

    pub(super) async fn dial_peer(self: &Arc<Self>, room: &Arc<Room>, peer: PublicKey) -> Result<()> {
        let admit = self.my_admit(room)?;
        let conn = timeout(CONNECT_TIMEOUT, self.endpoint.connect(peer, ALPN_PEER))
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
            let hello: PeerMsg = read_frame(&mut recv).await?;
            anyhow::Ok((send, recv, hello))
        })
        .await
        .context("handshake timed out")?;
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
        let peer = conn.remote_id();
        let starting = self.begin_handshake(peer)?;
        let (mut send, recv, hello) = timeout(HANDSHAKE_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            let hello: PeerMsg = read_frame(&mut recv).await?;
            anyhow::Ok((send, recv, hello))
        })
        .await
        .context("handshake timed out")??;
        let PeerMsg::Hello { room: id, .. } = &hello else {
            bail!("expected hello");
        };
        let room = lock(&self.rooms)
            .get(id)
            .cloned()
            .context("unknown room")?;
        self.check_hello(&room, &peer, &hello)?;
        ensure!(self.make_room_for(&room, &peer), "enough connections already");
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

    /// Runs an authenticated member connection until it ends.
    pub(super) async fn run_peer(
        self: &Arc<Self>,
        room: &Arc<Room>,
        conn: Connection,
        mut send: SendStream,
        mut recv: RecvStream,
        peer: PublicKey,
        we_dialed: bool,
    ) {
        let conn_id = self.conn_ids.fetch_add(1, Ordering::Relaxed);
        let policy = self.policy();
        let (tx, mut rx) = mpsc::channel::<PeerMsg>(PEER_QUEUE);
        // Catching the peer up has a queue of its own: it fills only as fast as the
        // connection empties it, and new events do not wait behind it.
        let (sync_tx, mut sync_rx) = mpsc::channel::<PeerMsg>(2);
        {
            // Both sides may have dialled at once. Each keeps the connection opened by
            // whichever of the two has the smaller id, so they agree on the survivor.
            let mut peers = lock(&room.peers);
            if let Some(old) = peers.get(&peer) {
                let dialer = |we: bool| if we { self.me } else { peer };
                if dialer(we_dialed) > dialer(old.we_dialed) {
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
                    voice_rate: Bucket::new(100.0, 75.0),
                    since: Instant::now(),
                },
            );
        }
        lock(&room.dial_backoff).remove(&peer);
        debug!(me = %self.me.fmt_short(), peer = %peer.fmt_short(), we_dialed, "peer connected");
        let _ = tx.try_send(PeerMsg::Have {
            heads: self.have_heads(room),
        });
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

        // Further streams on the connection are requests for images. Only so many are
        // answered at once, and only so many bytes: the rest wait unopened, or are told to
        // look elsewhere.
        let streams = {
            let (inner, r, conn) = (self.clone(), room.clone(), conn.clone());
            let slots = Arc::new(Semaphore::new(policy.serve_parallel));
            let upload = Arc::new(Mutex::new(Bucket::new(
                policy.serve_burst as f64,
                policy.serve_rate as f64,
            )));
            tokio::spawn(async move {
                loop {
                    let Ok(slot) = slots.clone().acquire_owned().await else {
                        break;
                    };
                    let Ok((send, recv)) = conn.accept_bi().await else {
                        break;
                    };
                    let (inner, r, upload) = (inner.clone(), r.clone(), upload.clone());
                    tokio::spawn(async move {
                        let mut recv = recv;
                        let Ok(Ok(request)) =
                            timeout(HANDSHAKE_TIMEOUT, read_frame_bytes(&mut recv)).await
                        else {
                            return;
                        };
                        if request == WATCH_REQUEST {
                            // Lasts as long as they watch: not one of the image slots.
                            drop(slot);
                            if let Err(err) = inner.serve_watch(&r, peer, conn_id, send, recv).await {
                                debug!("stopped sending video: {err:#}");
                            }
                            return;
                        }
                        if let Err(err) = inner.serve_blob(&r, &request, send, &upload).await {
                            debug!("image request failed: {err:#}");
                        }
                        drop(slot);
                    });
                }
            })
        };

        // What one peer may send us and ask of us. Each allows a burst big enough for any
        // real catching up, then a steady rate. Past it we simply read more slowly, so the
        // excess waits at their end instead of filling our disk and everyone's screen.
        let mut events_in = Bucket::new(20_000.0, 20.0);
        let mut bytes_in = Bucket::new(32.0 * 1024.0 * 1024.0, 128.0 * 1024.0);
        let mut haves = Bucket::new(4.0, 0.2);
        let mut voice_changes = Bucket::new(6.0, 1.0);
        let sync_budget = Arc::new(Mutex::new(Bucket::new(
            32.0 * 1024.0 * 1024.0,
            256.0 * 1024.0,
        )));
        let mut sync: Option<JoinHandle<()>> = None;
        let mut last_gap_request: Option<Instant> = None;
        loop {
            let Ok(msg) = read_frame_bytes(&mut recv).await.and_then(|b| PeerMsg::decode(&b)) else {
                break;
            };
            match msg {
                PeerMsg::Hello { .. } => break,
                PeerMsg::Have { heads } => {
                    if heads.len() > 4096 {
                        break;
                    }
                    // One catch-up at a time: one that is running already sends everything
                    // this would, and whatever arrives while it does.
                    if sync.as_ref().is_none_or(|task| task.is_finished()) {
                        let wait = haves.take(1.0);
                        if !wait.is_zero() {
                            tokio::time::sleep(wait).await;
                        }
                        sync = Some(tokio::spawn(self.clone().send_missing(
                            room.clone(),
                            heads,
                            sync_tx.clone(),
                            sync_budget.clone(),
                        )));
                    }
                }
                PeerMsg::Events(events) => {
                    let mut gap = false;
                    let count = events.len();
                    let mut bytes = 0;
                    for ev in events {
                        bytes += ev.payload.len();
                        match self.apply(room, ev, Some(peer)) {
                            Ok(Applied::Gap) => gap = true,
                            Ok(_) => {}
                            Err(err) => debug!("rejected event: {err:#}"),
                        }
                    }
                    if gap && last_gap_request.is_none_or(|at| at.elapsed() > Duration::from_secs(2)) {
                        last_gap_request = Some(Instant::now());
                        let _ = tx.try_send(PeerMsg::Have {
                            heads: self.have_heads(room),
                        });
                    }
                    let wait = events_in
                        .take(count as f64)
                        .max(bytes_in.take(bytes as f64));
                    if !wait.is_zero() {
                        tokio::time::sleep(wait.min(Duration::from_secs(30))).await;
                    }
                }
                PeerMsg::Voice { channel, muted, stream } => {
                    let wait = voice_changes.take(1.0);
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                    if let Some(p) = lock(&room.peers).get_mut(&peer) {
                        if p.conn_id == conn_id {
                            p.voice = channel;
                            p.muted = muted;
                            p.stream = stream
                                .filter(|_| channel.is_some())
                                .map(|title| title.chars().take(MAX_STREAM_TITLE).collect());
                        }
                    }
                    // Our screen is for those in the channel with us.
                    let ours = lock(&self.voice).at.filter(|(r, _)| *r == room.id);
                    if ours.map(|(_, c)| c) != channel {
                        self.drop_viewer(peer, conn_id);
                    }
                    self.emit_room(room);
                }
            }
        }

        if let Some(task) = sync {
            task.abort();
        }
        debug!(me = %self.me.fmt_short(), peer = %peer.fmt_short(), "peer disconnected");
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
        }
    }
}
