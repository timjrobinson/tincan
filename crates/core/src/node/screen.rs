//! Showing a screen to the voice channel, and watching someone else's.
//!
//! What we are showing and who is watching live in `MyVoice`, under the same lock as
//! where we are in voice: a stream belongs to the channel it was started in, and each
//! start is a session of its own, so frames and a "stop" from an earlier one do nothing.

use super::*;

/// Frames waiting to be written to one viewer: about half a second at 60 a second. One
/// who falls further behind than that skips ahead to the next key frame.
const VIEWER_QUEUE: usize = 30;
/// How long one frame may take to reach a viewer before they are given up on.
const VIDEO_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// What we are showing of our screen.
pub(super) struct Showing {
    /// Which start this is. `stream_send` and `stream_stop` name it.
    pub(super) session: u64,
    pub(super) title: String,
}

/// Someone watching our screen.
pub(super) struct Viewer {
    conn_id: u64,
    queue: Arc<ViewerQueue>,
    /// Nothing is of use to them before the next key frame.
    need_key: bool,
}

/// Frames on their way to one viewer. Emptied from the sending side when they fall behind,
/// which a channel could not do.
#[derive(Default)]
struct ViewerQueue {
    frames: Mutex<VecDeque<VideoFrame>>,
    wake: Notify,
    closed: AtomicBool,
}

impl ViewerQueue {
    /// The next frame, or `None` once we have stopped sending to them: at once, whatever
    /// is still waiting.
    async fn next(&self) -> Option<VideoFrame> {
        loop {
            let waiting = self.wake.notified();
            if self.closed.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(frame) = lock(&self.frames).pop_front() {
                return Some(frame);
            }
            waiting.await;
        }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.queue.closed.store(true, Ordering::Relaxed);
        self.queue.wake.notify_one();
    }
}

impl Node {
    /// Starts showing our screen to the voice channel we are in, under this title. Says
    /// only that there is something to watch: frames go out with `stream_send`, to those
    /// who ask. Returns the session, which `stream_send` and `stream_stop` take.
    pub fn stream_start(&self, title: &str) -> Result<u64> {
        let inner = &self.0;
        let title = clean_label(title, MAX_STREAM_TITLE);
        let (room, session) = {
            let mut v = lock(&inner.voice);
            let Some((room, _)) = v.at else {
                bail!("join a voice channel first");
            };
            v.sessions += 1;
            let session = v.sessions;
            v.showing = Some(Showing { session, title });
            // Whoever was watching the stream before this one asks again.
            v.viewers.clear();
            (room, session)
        };
        inner.publish_viewers(false);
        if let Some(room) = lock(&inner.rooms).get(&room).cloned() {
            inner.announce_voice(&room);
        }
        inner.emit_my_voice();
        Ok(session)
    }

    /// Stops showing our screen: that session if one is named, whatever is showing if not.
    pub fn stream_stop(&self, session: Option<u64>) {
        let inner = &self.0;
        let at = {
            let mut v = lock(&inner.voice);
            let named = v
                .showing
                .as_ref()
                .is_some_and(|s| session.is_none_or(|id| id == s.session));
            if !named {
                return;
            }
            v.showing = None;
            v.viewers.clear();
            v.at
        };
        inner.publish_viewers(false);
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

    /// Hands one encoded frame of a session to everyone watching it. A frame of a session
    /// that is over goes nowhere.
    pub fn stream_send(&self, session: u64, frame: VideoFrame) {
        let inner = &self.0;
        if frame.data.len() > MAX_VIDEO_FRAME {
            // No viewer would take it. Better a picture late than a stream cut off.
            inner.demand.send_modify(|d| d.key += 1);
            return;
        }
        let mut behind = false;
        {
            let mut v = lock(&inner.voice);
            if v.showing.as_ref().is_none_or(|s| s.session != session) {
                return;
            }
            for viewer in v.viewers.values_mut() {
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
        }
        if behind {
            inner.demand.send_modify(|d| d.key += 1);
        }
    }

    /// Starts watching what a device in our voice channel is showing. The frames come out
    /// of the receiver, beginning with a key frame; dropping it stops watching, and it
    /// ends by itself when they stop showing or cannot be reached.
    pub async fn stream_watch(
        &self,
        room: &RoomId,
        device: &DeviceId,
    ) -> Result<mpsc::Receiver<VideoFrame>> {
        let inner = &self.0;
        let room = inner.room(room)?;
        let conn = lock(&room.peers)
            .get(device)
            .filter(|p| p.stream.is_some() && !p.revoked)
            .map(|p| p.conn.clone())
            .context("they are not showing their screen")?;
        let (mut send, mut recv) = timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame_bytes(&mut send, WATCH_REQUEST).await?;
            let reply: WatchReply = read_frame(&mut recv).await?;
            match reply {
                WatchReply::Ok { codec } if codec == "h264" => anyhow::Ok((send, recv)),
                WatchReply::Ok { .. } => {
                    bail!("their stream is in a form this version cannot show")
                }
                WatchReply::No => {
                    bail!("their stream is not open to you: join their voice channel")
                }
            }
        })
        .await
        .context("they did not answer")??;
        let (tx, rx) = mpsc::channel(VIEWER_QUEUE);
        tokio::spawn(async move {
            let read = async {
                loop {
                    let mut head = [0u8; VIDEO_HEAD];
                    recv.read_exact(&mut head).await?;
                    let (len, key, ts) = read_video_head(&head);
                    ensure!(len <= MAX_VIDEO_FRAME, "frame too large");
                    let mut data = vec![0u8; len];
                    recv.read_exact(&mut data).await?;
                    let frame = VideoFrame {
                        key,
                        ts,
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
    /// Sends what we are showing of our screen to a member who asked, for as long as they
    /// keep the stream open and we keep showing.
    pub(super) async fn serve_watch(
        &self,
        room: &Room,
        peer: DeviceId,
        conn_id: u64,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        let queue = Arc::new(ViewerQueue::default());
        // To those in the channel with us, and no more of them than we can send to.
        // Decided in one go: where we are, what we show, where they are, who watches.
        let admitted = {
            let mut v = lock(&self.voice);
            let showing = v
                .showing
                .is_some()
                .then(|| v.channel_in(&room.id))
                .flatten();
            let allowed = showing.is_some()
                && lock(&room.peers)
                    .get(&peer)
                    .is_some_and(|p| p.conn_id == conn_id && !p.revoked && p.voice == showing);
            let room_for_one = v.viewers.len() < MAX_VIEWERS || v.viewers.contains_key(&peer);
            if allowed && room_for_one {
                // Asking again replaces what they were being sent before.
                v.viewers.insert(
                    peer,
                    Viewer {
                        conn_id,
                        queue: queue.clone(),
                        need_key: true,
                    },
                );
                Some(v.viewers.len())
            } else {
                None
            }
        };
        let Some(viewers) = admitted else {
            write_frame(&mut send, &WatchReply::No).await?;
            send.finish()?;
            return Ok(());
        };
        let _ = viewers;
        self.publish_viewers(true);
        self.emit_my_voice();

        let sending = async {
            write_frame(
                &mut send,
                &WatchReply::Ok {
                    codec: "h264".into(),
                },
            )
            .await?;
            while let Some(frame) = queue.next().await {
                let head = video_head(frame.data.len(), frame.key, frame.ts);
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
            let mut v = lock(&self.voice);
            let ours = v
                .viewers
                .get(&peer)
                .is_some_and(|w| Arc::ptr_eq(&w.queue, &queue));
            if ours {
                v.viewers.remove(&peer);
            }
            ours.then(|| v.viewers.len())
        };
        if let Some(left) = gone {
            let _ = left;
            self.publish_viewers(false);
            self.emit_my_voice();
        }
        result
    }

    /// Tells the shell how many are watching, and with `key` that a key frame is wanted.
    /// The number is read and sent under the one lock, so that two viewers coming and
    /// going at once cannot leave the shell with the count of whichever was slower.
    pub(super) fn publish_viewers(&self, key: bool) {
        let v = lock(&self.voice);
        let viewers = v.viewers.len();
        self.demand.send_modify(|d| {
            d.viewers = viewers;
            if key {
                d.key += 1;
            }
        });
    }

    /// Stops sending our screen to one device, if that is its connection.
    pub(super) fn drop_viewer(&self, peer: DeviceId, conn_id: u64) {
        let left = {
            let mut v = lock(&self.voice);
            if v.viewers.get(&peer).is_none_or(|w| w.conn_id != conn_id) {
                return;
            }
            v.viewers.remove(&peer);
            v.viewers.len()
        };
        let _ = left;
        self.publish_viewers(false);
        self.emit_my_voice();
    }
}
