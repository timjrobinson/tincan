//! Voice: where we are, telling the room, and the audio datagrams.

use super::*;

/// How long a passed-on voice note counts for. They are repeated every `DIAL_TICK`.
pub(super) const PRESENCE_TTL: Duration = Duration::from_secs(20);
const PRESENCE_MIN_GAP: Duration = Duration::from_millis(900);
/// The largest Opus frame there is.
const MAX_VOICE_FRAME: usize = 1275;

impl Node {
    pub fn voice_join(&self, room: &RoomId, channel: ChannelId) -> Result<()> {
        let inner = &self.0;
        let room = inner.room(room)?;
        {
            let st = lock(&room.state);
            ensure!(st.status == Status::Joined, "not a member of this chatroom");
            ensure!(st.is_voice_channel(channel), "no such voice channel");
        }
        let (previous, moved) = {
            let mut v = lock(&inner.voice);
            let previous = v.at.replace((room.id, channel));
            let moved = previous != v.at;
            // What was being shown was for the channel we were in.
            if moved {
                v.showing = None;
                v.viewers.clear();
            }
            (previous, moved)
        };
        if moved {
            inner.demand.send_modify(|d| d.viewers = 0);
        }
        if let Some((old, _)) = previous.filter(|(old, _)| *old != room.id) {
            if let Some(old) = lock(&inner.rooms).get(&old).cloned() {
                inner.announce_voice(&old);
            }
        }
        inner.announce_voice(&room);
        inner.emit_my_voice();
        Ok(())
    }

    pub fn voice_leave(&self) {
        let inner = &self.0;
        let previous = {
            let mut v = lock(&inner.voice);
            v.showing = None;
            v.viewers.clear();
            v.at.take()
        };
        inner.demand.send_modify(|d| d.viewers = 0);
        if let Some((room, _)) = previous {
            if let Some(room) = lock(&inner.rooms).get(&room).cloned() {
                inner.announce_voice(&room);
            }
            inner.emit_my_voice();
        }
    }

    pub fn voice_set_muted(&self, muted: bool) {
        let inner = &self.0;
        let at = {
            let mut v = lock(&inner.voice);
            v.muted = muted;
            v.at
        };
        if let Some((room, _)) = at {
            if let Some(room) = lock(&inner.rooms).get(&room).cloned() {
                inner.announce_voice(&room);
            }
        }
        inner.emit_my_voice();
    }

    /// Sends one encoded audio frame to everyone in our voice channel.
    pub fn voice_send(&self, frame: &[u8]) {
        let inner = &self.0;
        let (room, channel, seq) = {
            let mut v = lock(&inner.voice);
            let Some((room, channel)) = v.at else { return };
            if v.muted {
                return;
            }
            v.seq = v.seq.wrapping_add(1);
            (room, channel, v.seq)
        };
        let Some(room) = lock(&inner.rooms).get(&room).cloned() else {
            return;
        };
        let mut buf = Vec::with_capacity(frame.len() + 5);
        buf.push(VOICE_TAG);
        buf.extend_from_slice(&seq.to_le_bytes());
        buf.extend_from_slice(frame);
        let buf = Bytes::from(buf);
        for peer in lock(&room.peers).values() {
            if peer.voice == Some(channel) && !peer.revoked {
                let _ = peer.conn.send_datagram(buf.clone());
            }
        }
    }
}

impl Inner {
    /// Devices we are not connected to that are known to be in our voice channel here.
    pub(super) fn voice_mates(&self, room: &Room) -> HashSet<PublicKey> {
        let Some(channel) = lock(&self.voice).channel_in(&room.id) else {
            return HashSet::new();
        };
        lock(&room.voice_seen)
            .iter()
            .filter(|(_, seen)| seen.live() == Some(channel))
            .map(|(id, _)| *id)
            .collect()
    }

    pub(super) fn my_voice_view(&self) -> Option<MyVoiceView> {
        let (at, muted, stream, watching) = {
            let v = lock(&self.voice);
            let watching: Vec<PublicKey> = v.viewers.keys().copied().collect();
            (v.at, v.muted, v.title(), watching)
        };
        let (room, channel) = at?;
        let mut viewers: Vec<String> = Vec::new();
        if stream.is_some() {
            if let Some(room) = lock(&self.rooms).get(&room).cloned() {
                let st = lock(&room.state);
                for device in watching {
                    let person = st.person_of(&device).to_string();
                    if !viewers.contains(&person) {
                        viewers.push(person);
                    }
                }
            }
            viewers.sort();
        }
        Some(MyVoiceView {
            room: room.to_string(),
            channel,
            muted,
            stream,
            viewers,
        })
    }

    pub(super) fn emit_my_voice(&self) {
        self.emit(UiEvent::MyVoice {
            voice: self.my_voice_view(),
        });
    }

    pub(super) fn voice_msg(&self, room: &Room) -> Option<PeerMsg> {
        let v = lock(&self.voice);
        v.channel_in(&room.id).map(|channel| PeerMsg::Voice {
            channel: Some(channel),
            muted: v.muted,
            stream: v.title(),
        })
    }

    /// Tells a room's members where we are in voice, or that we are not.
    pub(super) fn announce_voice(&self, room: &Room) {
        let msg = self.voice_msg(room).unwrap_or(PeerMsg::Voice {
            channel: None,
            muted: false,
            stream: None,
        });
        for peer in lock(&room.peers).values() {
            peer.send(msg.clone());
        }
        if self.is_large(room) {
            self.send_presence(room);
        }
        self.emit_room(room);
    }

    /// Whether the room has more devices than connect to each other directly.
    pub(super) fn is_large(&self, room: &Room) -> bool {
        let devices = lock(&room.state)
            .members
            .iter()
            .filter(|(_, m)| m.active)
            .count();
        devices > self.policy().peers_want + 1
    }

    /// Hands every peer a signed note of where we are in voice, for them to pass on to the
    /// members we are not connected to.
    pub(super) fn send_presence(&self, room: &Room) {
        let (channel, muted) = {
            let v = lock(&self.voice);
            (v.channel_in(&room.id), v.muted)
        };
        let note = VoiceNote::create(&room.id, &self.secret, channel, muted, now_ms());
        let Ok(body) = postcard::to_stdvec(&note) else {
            return;
        };
        let mut buf = Vec::with_capacity(body.len() + 1);
        buf.push(PRESENCE_TAG);
        buf.extend_from_slice(&body);
        let buf = Bytes::from(buf);
        for peer in lock(&room.peers).values() {
            let _ = peer.conn.send_datagram(buf.clone());
        }
    }

    /// A voice note about some member arrived from `from`. If it is news it is recorded and
    /// passed on.
    pub(super) fn on_presence(&self, room: &Room, from: PublicKey, data: Bytes) {
        // Passing these on costs every member something, so each is held to a budget.
        let allowed = lock(&room.peers)
            .get(&from)
            .is_some_and(|p| !p.revoked && lock(&p.budget.presence).try_take(1.0));
        if !allowed {
            return;
        }
        let Some(note) = VoiceNote::decode(&data[1..]) else {
            return;
        };
        {
            let st = lock(&room.state);
            if note.device == self.me || !st.is_active(&note.device) {
                return;
            }
            // Only a voice channel of this room: anything else is nowhere.
            if note.channel.is_some_and(|c| !st.is_voice_channel(c)) {
                return;
            }
        }
        // Newer than the last one, and not so soon after it that passing these on could
        // be made into a flood.
        let news = lock(&room.voice_seen)
            .get(&note.device)
            .is_none_or(|old| note.stamp > old.stamp && old.at.elapsed() >= PRESENCE_MIN_GAP);
        if !news || note.verify(&room.id).is_err() {
            return;
        }
        let before = lock(&room.voice_seen).insert(
            note.device,
            Seen {
                channel: note.channel,
                muted: note.muted,
                stamp: note.stamp,
                at: Instant::now(),
            },
        );
        for (id, peer) in lock(&room.peers).iter() {
            if *id != from && *id != note.device {
                let _ = peer.conn.send_datagram(data.clone());
            }
        }
        let before = before.map_or((None, false), |old| (old.live(), old.muted));
        if before != (note.channel, note.muted) && (before.0.is_some() || note.channel.is_some()) {
            self.emit_room(room);
            // They may be someone to connect to now.
            room.poke.notify_one();
        }
    }

    pub(super) fn on_datagram(&self, room: &Room, peer: PublicKey, data: Bytes) {
        match data.first() {
            Some(&VOICE_TAG) => self.on_voice(room, peer, data),
            Some(&PRESENCE_TAG) => self.on_presence(room, peer, data),
            _ => {}
        }
    }

    pub(super) fn on_voice(&self, room: &Room, peer: PublicKey, data: Bytes) {
        if data.len() < 6 || data.len() > 5 + MAX_VOICE_FRAME {
            return;
        }
        let Some(channel) = lock(&self.voice).channel_in(&room.id) else {
            return;
        };
        // In our channel, and not sending more frames than speech makes.
        let wanted = lock(&room.peers).get(&peer).is_some_and(|p| {
            p.voice == Some(channel) && !p.revoked && lock(&p.budget.voice_frames).try_take(1.0)
        });
        if !wanted {
            return;
        }
        let (person, claimed) = {
            let st = lock(&room.state);
            (st.person_of(&peer), st.claimed_of(&peer))
        };
        {
            let ignored = lock(&self.ignored);
            if ignored.contains(&person) || ignored.contains(&claimed) {
                return;
            }
        }
        let gain = lock(&self.volumes).get(&person).copied().unwrap_or(1.0);
        if gain <= 0.0 {
            return;
        }
        let seq = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
        let _ = self.voice_tx.try_send(VoicePacket {
            peer,
            seq,
            data: data.slice(5..),
            gain,
        });
    }
}
