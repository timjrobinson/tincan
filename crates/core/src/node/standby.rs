//! The room's own endpoint for join requests, and which of the owner's devices runs it.

use super::*;

/// How long the device a chatroom was made on has to be out of reach before another of the
/// owner's devices takes its join requests, and how often that is looked at.
const STANDBY_GRACE: Duration = Duration::from_secs(20);
const STANDBY_TICK: Duration = Duration::from_secs(5);

impl Inner {
    /// Opens the room's own endpoint, where people ask to join.
    pub(super) async fn host_joins(self: &Arc<Self>, room: &Arc<Room>) -> Result<()> {
        let key = room.signing_key().context("not the owner")?;
        ensure!(!room.is_closed(), "this chatroom has been left");
        let endpoint = bind_endpoint(&self.net, key.clone()).await?;
        let router = Router::builder(endpoint)
            .accept(
                ALPN_JOIN,
                JoinProto {
                    inner: Arc::downgrade(self),
                    room: Arc::downgrade(room),
                },
            )
            .spawn();
        let old = lock(&room.router).replace(router);
        if let Some(old) = old {
            let _ = old.shutdown().await;
        }
        if room.is_closed() {
            // Left while this was being opened.
            let router = lock(&room.router).take();
            if let Some(router) = router {
                let _ = router.shutdown().await;
            }
        }
        Ok(())
    }

    /// Whether this device should be taking a room's join requests although the room was
    /// not made on it: when it has the key and can see none of the owner's devices that is
    /// better placed, by the same order as for signing (`owner_route`).
    pub(super) fn should_stand_in(&self, room: &Room) -> bool {
        let made_on = {
            let st = lock(&room.state);
            if st.status != Status::Joined || !st.is_active(&self.me) {
                return false;
            }
            st.owner
        };
        // Data saver: a room's address is kept up only while the room is.
        self.awake(room)
            && !lock(&self.siblings).iter().any(|(id, s)| {
                s.modern
                    && (Some(*id) == made_on || s.keys.contains(&room.id) && *id < self.me)
            })
    }

    /// Hands the taking of join requests between the owner's devices as they come and go.
    pub(super) async fn standby_loop(self: Arc<Self>) {
        // Nothing to wait out between test clients on loopback.
        let grace = match self.net {
            NetMode::Local(_) => Duration::from_secs(1),
            NetMode::Default => STANDBY_GRACE,
        };
        let mut since: HashMap<RoomId, Instant> = HashMap::new();
        loop {
            tokio::time::sleep(STANDBY_TICK.min(grace)).await;
            let rooms: Vec<Arc<Room>> = lock(&self.rooms).values().cloned().collect();
            since.retain(|id, _| rooms.iter().any(|r| r.id == *id));
            for room in rooms {
                if room.signing_key().is_some() && !lock(&room.heals).is_empty() {
                    self.run_heals(&room).await;
                }
                if room.secret.is_some() {
                    // Ours again once nobody is standing in. Opened afresh, because the
                    // room's address was last announced by the device that was.
                    let away = lock(&self.siblings)
                        .values()
                        .any(|s| s.hosting.contains(&room.id));
                    if !away && room.stood_in.swap(false, Ordering::Relaxed) {
                        if let Err(err) = self.host_joins(&room).await {
                            warn!("could not reopen a chatroom to requests: {err:#}");
                        }
                    }
                    continue;
                }
                if room.key_copy.get().is_none() {
                    continue;
                }
                let hosting = lock(&room.router).is_some();
                if !self.should_stand_in(&room) {
                    since.remove(&room.id);
                    let router = lock(&room.router).take();
                    if let Some(router) = router {
                        let _ = router.shutdown().await;
                        self.broadcast_profile();
                    }
                } else if !hosting
                    && since.entry(room.id).or_insert_with(Instant::now).elapsed() >= grace
                {
                    match self.host_joins(&room).await {
                        Ok(()) => self.broadcast_profile(),
                        Err(err) => debug!("could not stand in for a chatroom: {err:#}"),
                    }
                }
            }
        }
    }
}
