//! Showing a screen to the voice channel, and watching someone else's.

use super::*;

impl Node {
    /// Starts showing our screen to the voice channel we are in, under this title. Says
    /// only that there is something to watch: frames go out with `stream_send`, to those
    /// who ask.
    pub fn stream_start(&self, title: &str) -> Result<()> {
        let inner = &self.0;
        let title: String = title
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_STREAM_TITLE)
            .collect();
        let room = {
            let mut v = lock(&inner.voice);
            let Some((room, _)) = v.at else {
                bail!("join a voice channel first");
            };
            v.stream = Some(title.trim().to_string());
            room
        };
        if let Some(room) = lock(&inner.rooms).get(&room).cloned() {
            inner.announce_voice(&room);
        }
        inner.emit_my_voice();
        Ok(())
    }

    pub fn stream_stop(&self) {
        let inner = &self.0;
        let at = {
            let mut v = lock(&inner.voice);
            if v.stream.take().is_none() {
                return;
            }
            v.at
        };
        inner.drop_viewers();
        if let Some((room, _)) = at {
            if let Some(room) = lock(&inner.rooms).get(&room).cloned() {
                inner.announce_voice(&room);
            }
        }
        inner.emit_my_voice();
    }

    /// How many are watching, and whether any of them needs a key frame.
    pub fn stream_demand(&self) -> watch::Receiver<StreamDemand> {
        self.0.demand.subscribe()
    }

    /// Hands one encoded frame to everyone watching.
    pub fn stream_send(&self, frame: VideoFrame) {
        let inner = &self.0;
        let mut behind = false;
        for viewer in lock(&inner.viewers).values_mut() {
            if viewer.need_key && !frame.key {
                continue;
            }
            viewer.need_key = false;
            let mut frames = lock(&viewer.queue.frames);
            if frames.len() >= VIEWER_QUEUE {
                // Too slow for this: what is waiting for them is let go, and they pick up
                // again at the next frame that stands on its own.
                frames.clear();
                viewer.need_key = !frame.key;
                behind |= viewer.need_key;
            }
            if !viewer.need_key {
                frames.push_back(frame.clone());
                viewer.queue.wake.notify_one();
            }
        }
        if behind {
            inner.demand.send_modify(|d| d.key += 1);
        }
    }

    /// Starts watching what a device in our voice channel is showing. The frames come out
    /// of the receiver, beginning with a key frame; dropping it stops watching, and it
    /// ends by itself when they stop showing or cannot be reached.
    pub async fn stream_watch(&self, room: &str, device: &str) -> Result<mpsc::Receiver<VideoFrame>> {
        let inner = &self.0;
        let room = inner.room(room)?;
        let device: PublicKey = device.parse().map_err(|_| anyhow!("bad device id"))?;
        let conn = lock(&room.peers)
            .get(&device)
            .filter(|p| p.stream.is_some())
            .map(|p| p.conn.clone())
            .context("they are not showing their screen")?;
        let (mut send, mut recv) = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            send.write_all(&(WATCH_REQUEST.len() as u32).to_le_bytes()).await?;
            send.write_all(WATCH_REQUEST).await?;
            let reply: WatchReply = read_frame(&mut recv).await?;
            match reply {
                WatchReply::Ok { codec } if codec == "h264" => anyhow::Ok((send, recv)),
                WatchReply::Ok { .. } => bail!("their stream is in a form this version cannot show"),
                WatchReply::No => bail!("their stream is not open to you: join their voice channel"),
            }
        })
        .await
        .context("they did not answer")??;
        let (tx, rx) = mpsc::channel(VIEWER_QUEUE);
        tokio::spawn(async move {
            let read = async {
                loop {
                    let mut head = [0u8; 13];
                    recv.read_exact(&mut head).await?;
                    let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
                    ensure!(len <= MAX_VIDEO_FRAME, "frame too large");
                    let mut data = vec![0u8; len];
                    recv.read_exact(&mut data).await?;
                    let frame = VideoFrame {
                        key: head[4] & VIDEO_KEY != 0,
                        ts: u64::from_le_bytes(head[5..13].try_into().expect("8 bytes")),
                        data: data.into(),
                    };
                    // Waits if the frames are not being taken, which the sender notices.
                    if tx.send(frame).await.is_err() {
                        break;
                    }
                }
                anyhow::Ok(())
            };
            tokio::select! {
                _ = read => {}
                _ = tx.closed() => {}
            }
            // Tells the other end we are no longer watching.
            let _ = send.finish();
            let _ = recv.stop(0u32.into());
        });
        Ok(rx)
    }
}

impl Inner {
    /// Stops sending our screen to everyone watching it.
    pub(super) fn drop_viewers(&self) {
        lock(&self.viewers).clear();
        self.demand.send_modify(|d| d.viewers = 0);
    }

    /// Sends what we are showing of our screen to a member who asked, for as long as they
    /// keep the stream open and we keep showing.
    pub(super) async fn serve_watch(
        &self,
        room: &Room,
        peer: PublicKey,
        conn_id: u64,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        // To those in the channel with us, and no more of them than we can send to.
        let showing = {
            let v = lock(&self.voice);
            v.at.filter(|(r, _)| *r == room.id && v.stream.is_some())
                .map(|(_, channel)| channel)
        };
        let allowed = showing.is_some()
            && lock(&room.peers)
                .get(&peer)
                .is_some_and(|p| p.conn_id == conn_id && p.voice == showing);
        let queue = Arc::new(ViewerQueue::default());
        let admitted = allowed && {
            let mut viewers = lock(&self.viewers);
            let room_for_one = viewers.len() < MAX_VIEWERS || viewers.contains_key(&peer);
            if room_for_one {
                // Asking again replaces what they were being sent before.
                viewers.insert(
                    peer,
                    Viewer {
                        conn_id,
                        queue: queue.clone(),
                        need_key: true,
                    },
                );
            }
            room_for_one
        };
        if !admitted {
            write_frame(&mut send, &WatchReply::No).await?;
            send.finish()?;
            return Ok(());
        }
        let viewers = lock(&self.viewers).len();
        self.demand.send_modify(|d| {
            d.viewers = viewers;
            d.key += 1;
        });
        self.emit_my_voice();

        let sending = async {
            write_frame(&mut send, &WatchReply::Ok { codec: "h264".into() }).await?;
            while let Some(frame) = queue.next().await {
                let mut head = [0u8; 13];
                head[..4].copy_from_slice(&(frame.data.len() as u32).to_le_bytes());
                head[4] = if frame.key { VIDEO_KEY } else { 0 };
                head[5..].copy_from_slice(&frame.ts.to_le_bytes());
                timeout(VIDEO_WRITE_TIMEOUT, async {
                    send.write_all(&head).await?;
                    send.write_all(&frame.data).await
                })
                .await
                .context("timed out")??;
            }
            anyhow::Ok(())
        };
        let result = tokio::select! {
            result = sending => result,
            // They closed their side: no longer watching.
            _ = recv.read_to_end(64) => Ok(()),
        };
        let _ = send.finish();
        // Unless they have asked again since and this is no longer their place.
        let gone = {
            let mut viewers = lock(&self.viewers);
            let ours = viewers.get(&peer).is_some_and(|v| Arc::ptr_eq(&v.queue, &queue));
            if ours {
                viewers.remove(&peer);
            }
            ours.then(|| viewers.len())
        };
        if let Some(left) = gone {
            self.demand.send_modify(|d| d.viewers = left);
            self.emit_my_voice();
        }
        result
    }

    /// Stops sending our screen to one device, if that is its connection.
    pub(super) fn drop_viewer(&self, peer: PublicKey, conn_id: u64) {
        let left = {
            let mut viewers = lock(&self.viewers);
            if viewers.get(&peer).is_none_or(|v| v.conn_id != conn_id) {
                return;
            }
            viewers.remove(&peer);
            viewers.len()
        };
        self.demand.send_modify(|d| d.viewers = left);
        self.emit_my_voice();
    }
}
