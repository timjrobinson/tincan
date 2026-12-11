//! A room's state, derived by folding its event log.

use std::collections::HashMap;

use anyhow::{bail, ensure, Result};
use iroh::PublicKey;

use crate::{
    store::JoinRequestRow,
    types::{
        thumb_url, to_hex, ChannelKind, ChannelView, Event, EventBody, ImageView, MessageView, RoomId,
        SignedEvent,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Asked to join; waiting for the owner.
    Pending,
    Joined,
    Denied,
    /// The owner removed us.
    Removed,
}

impl Status {
    pub fn as_str(&self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Joined => "joined",
            Status::Denied => "denied",
            Status::Removed => "removed",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "joined" => Status::Joined,
            "denied" => Status::Denied,
            "removed" => Status::Removed,
            _ => Status::Pending,
        }
    }
}

/// One admitted device. Sequence numbers, removal and connections are all per device; names
/// and what the interface shows are per person.
#[derive(Debug, Clone)]
pub struct Member {
    /// Who the device belongs to, by its admission. For a person's first device, itself.
    pub person: PublicKey,
    /// Whether the device has shown that: it is the person's own key, or has posted a
    /// certificate signed with it (`EventBody::Cert`). The admission alone is only the
    /// owner's word.
    pub proven: bool,
    pub active: bool,
    /// While removed: the first sequence number of theirs that no longer counts.
    pub cutoff: Option<u64>,
    /// After being let back in, their log resumes here. They must have recovered everything
    /// before it from the others before writing again.
    pub min_seq: u64,
}

pub struct RoomState {
    pub status: Status,
    pub name: String,
    pub owner: Option<PublicKey>,
    /// Next expected sequence number per author.
    pub heads: HashMap<PublicKey, u64>,
    pub channels: Vec<ChannelView>,
    /// Devices, in order of admission.
    pub members: Vec<(PublicKey, Member)>,
    /// Display name per person.
    pub names: HashMap<PublicKey, PersonName>,
    /// Each member's most recent admission event.
    pub admits: HashMap<PublicKey, SignedEvent>,
    pub join_requests: Vec<JoinRequestRow>,
}

#[derive(Debug, Clone)]
pub struct PersonName {
    pub name: String,
    /// Which rename this came from: its time, author and sequence number. The greatest wins,
    /// so devices renaming at once still agree whatever order the events arrive in. Zero for
    /// a name that only came with an admission.
    pub stamp: (u64, [u8; 32], u64),
    /// The name this one replaced, to show beside a recent change. Not agreed between
    /// peers: it depends on the order renames were seen in.
    pub previous: Option<String>,
}

pub enum Check {
    New(Event),
    /// Already have it.
    Dup,
    /// Earlier events by this author are missing.
    Gap,
}

pub enum Effect {
    Message(MessageView),
    /// Forget what `member` wrote from `from` onwards.
    Trim { member: PublicKey, from: u64 },
    Admitted(PublicKey),
    Removed(PublicKey),
    /// Something other than a message changed.
    Changed,
}

impl RoomState {
    pub fn new(status: Status, name: String, owner: Option<PublicKey>) -> Self {
        Self {
            status,
            name,
            owner,
            heads: HashMap::new(),
            channels: Vec::new(),
            members: Vec::new(),
            names: HashMap::new(),
            admits: HashMap::new(),
            join_requests: Vec::new(),
        }
    }

    pub fn head(&self, author: &PublicKey) -> u64 {
        self.heads.get(author).copied().unwrap_or(0)
    }

    pub fn member(&self, id: &PublicKey) -> Option<&Member> {
        self.members.iter().find(|(k, _)| k == id).map(|(_, m)| m)
    }

    fn member_mut(&mut self, id: &PublicKey) -> Option<&mut Member> {
        self.members
            .iter_mut()
            .find(|(k, _)| k == id)
            .map(|(_, m)| m)
    }

    pub fn is_active(&self, id: &PublicKey) -> bool {
        self.member(id).is_some_and(|m| m.active)
    }

    /// Whose words a device's are: the person it has proved it belongs to. A device that
    /// has not, or that we have no admission for, speaks only for itself.
    pub fn person_of(&self, device: &PublicKey) -> PublicKey {
        self.member(device)
            .filter(|m| m.proven)
            .map_or(*device, |m| m.person)
    }

    /// Who the device's admission says it belongs to, proved or not. For grouping, counting
    /// and removing devices, and for ignoring: never for whose name goes on a message.
    pub fn claimed_of(&self, device: &PublicKey) -> PublicKey {
        self.member(device).map_or(*device, |m| m.person)
    }

    /// The person's devices that are currently admitted.
    pub fn devices_of(&self, person: &PublicKey) -> Vec<PublicKey> {
        self.members
            .iter()
            .filter(|(_, m)| m.active && m.person == *person)
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn person_active(&self, person: &PublicKey) -> bool {
        self.members
            .iter()
            .any(|(_, m)| m.active && m.person == *person)
    }

    /// How many people, not devices, are in the room.
    pub fn active_people(&self) -> usize {
        let mut people: Vec<_> = self
            .members
            .iter()
            .filter(|(_, m)| m.active)
            .map(|(_, m)| m.person)
            .collect();
        people.sort();
        people.dedup();
        people.len()
    }

    fn admit(&mut self, device: &PublicKey, person: &PublicKey, name: &str) {
        match self.member_mut(device) {
            Some(m) => {
                m.active = true;
                m.proven = device == person || (m.proven && m.person == *person);
                m.person = *person;
                if let Some(cutoff) = m.cutoff.take() {
                    m.min_seq = cutoff;
                }
            }
            None => self.members.push((
                *device,
                Member {
                    person: *person,
                    proven: device == person,
                    active: true,
                    cutoff: None,
                    min_seq: 0,
                },
            )),
        }
        // Only for someone with no name yet, so a rename wins whichever is seen first.
        self.names.entry(*person).or_insert_with(|| PersonName {
            name: name.to_string(),
            stamp: (0, [0; 32], 0),
            previous: None,
        });
    }

    /// The channel that join and removal notices go to.
    fn notice_channel(&self) -> Option<u32> {
        self.channels
            .iter()
            .find(|c| c.kind == ChannelKind::Text)
            .map(|c| c.id)
    }

    /// Decides whether a received event may be added to the log right now.
    pub fn check(&self, room: &RoomId, ev: &SignedEvent) -> Result<Check> {
        let next = self.head(&ev.author);
        if ev.seq < next {
            return Ok(Check::Dup);
        }
        let from_room = ev.author == *room;
        if !from_room {
            let Some(member) = self.member(&ev.author) else {
                bail!("event from someone who was never admitted");
            };
            if let Some(cutoff) = member.cutoff {
                ensure!(ev.seq < cutoff, "event from a removed member");
            }
        }
        if ev.seq > next {
            return Ok(Check::Gap);
        }
        let event = ev.verify(room)?;
        let room_only = matches!(
            event.body,
            EventBody::RoomMeta { .. }
                | EventBody::Channel { .. }
                | EventBody::Admit { .. }
                | EventBody::AdmitDevice { .. }
                | EventBody::Remove { .. }
        );
        ensure!(room_only == from_room, "event type not allowed for this author");
        Ok(Check::New(event))
    }

    /// Folds an accepted event into the state. Also used, ignoring the effects, to rebuild
    /// the state from the stored log.
    pub fn reduce(&mut self, ev: &SignedEvent, event: &Event, now: u64) -> Vec<Effect> {
        self.heads.insert(ev.author, ev.seq + 1);
        let ts = event.ts.min(now);
        let id = format!("{}:{}", ev.author, ev.seq);
        let mut out = Vec::new();
        match &event.body {
            EventBody::RoomMeta { name, owner } => {
                self.name = name.clone();
                self.owner = Some(*owner);
                out.push(Effect::Changed);
            }
            EventBody::Channel { id, kind, name } => {
                match self.channels.iter_mut().find(|c| c.id == *id) {
                    Some(c) => c.name = name.clone(),
                    None => self.channels.push(ChannelView {
                        id: *id,
                        kind: *kind,
                        name: name.clone(),
                    }),
                }
                out.push(Effect::Changed);
            }
            EventBody::Admit { .. } | EventBody::AdmitDevice { .. } => {
                let (device, person, name) = match &event.body {
                    EventBody::AdmitDevice {
                        device,
                        person,
                        name,
                    } => (device, person, name),
                    EventBody::Admit { member, name } => (member, member, name),
                    _ => unreachable!(),
                };
                // Keep the newest: someone let back in replays their earlier admissions too.
                if self.admits.get(device).is_none_or(|a| a.seq <= ev.seq) {
                    self.admits.insert(*device, ev.clone());
                }
                // Another device of someone already here is not news.
                let arrived = !self.person_active(person);
                self.admit(device, person, name);
                if let Some(channel) = self.notice_channel().filter(|_| arrived) {
                    out.push(Effect::Message(MessageView {
                        id,
                        channel,
                        author: person.to_string(),
                        ts,
                        kind: "system".into(),
                        text: "joined".into(),
                        image: None,
                    }));
                }
                out.push(Effect::Admitted(*device));
            }
            EventBody::Remove { member, upto } => {
                // Whatever of theirs the owner had not seen when removing them is discarded
                // everywhere, so every peer ends up with the same log for them.
                let head = self.head(member);
                let upto = *upto;
                if self.member(member).is_some_and(|m| m.active) {
                    if let Some(m) = self.member_mut(member) {
                        m.active = false;
                        m.cutoff = Some(upto);
                        if head > upto {
                            self.heads.insert(*member, upto);
                            out.push(Effect::Trim {
                                member: *member,
                                from: upto,
                            });
                        }
                        // Said once, when the last of the person's devices goes.
                        let person = self.claimed_of(member);
                        let gone = !self.person_active(&person);
                        if let Some(channel) = self.notice_channel().filter(|_| gone) {
                            out.push(Effect::Message(MessageView {
                                id,
                                channel,
                                author: person.to_string(),
                                ts,
                                kind: "system".into(),
                                text: "removed".into(),
                                image: None,
                            }));
                        }
                        out.push(Effect::Removed(*member));
                    }
                }
            }
            EventBody::Message { channel, .. }
            | EventBody::Image { channel, .. }
            | EventBody::ImageV2 { channel, .. } => {
                let is_text = self
                    .channels
                    .iter()
                    .any(|c| c.id == *channel && c.kind == ChannelKind::Text);
                let (text, image) = match &event.body {
                    EventBody::Image {
                        hash,
                        size,
                        width,
                        height,
                        text,
                        ..
                    } => (
                        text,
                        Some(ImageView {
                            hash: to_hex(hash),
                            width: *width,
                            height: *height,
                            size: *size,
                            available: false,
                            held: false,
                            thumb: None,
                        }),
                    ),
                    EventBody::ImageV2 {
                        hash,
                        size,
                        width,
                        height,
                        text,
                        thumb,
                        ..
                    } => (
                        text,
                        Some(ImageView {
                            hash: to_hex(hash),
                            width: (*width).clamp(1, 16384),
                            height: (*height).clamp(1, 16384),
                            size: *size,
                            available: false,
                            held: false,
                            thumb: thumb_url(thumb),
                        }),
                    ),
                    EventBody::Message { text, .. } => (text, None),
                    _ => unreachable!(),
                };
                if is_text {
                    out.push(Effect::Message(MessageView {
                        id,
                        channel: *channel,
                        author: self.person_of(&ev.author).to_string(),
                        ts,
                        kind: "text".into(),
                        text: text.clone(),
                        image,
                    }));
                }
            }
            EventBody::Cert { cert } => {
                if let Some(m) = self.member_mut(&ev.author) {
                    if !m.proven && cert.person == m.person && cert.verify(&ev.author).is_ok() {
                        m.proven = true;
                        out.push(Effect::Changed);
                    }
                }
            }
            EventBody::Profile { name } => {
                if self.member(&ev.author).is_some() {
                    let person = self.person_of(&ev.author);
                    // The author's own clock, unclamped: this has to come out the same for
                    // everyone, whenever they receive it.
                    let stamp = (event.ts, *ev.author.as_bytes(), ev.seq);
                    if self.names.get(&person).is_none_or(|n| n.stamp < stamp) {
                        let previous = self
                            .names
                            .get(&person)
                            .map(|n| n.name.clone())
                            .filter(|old| old != name);
                        self.names.insert(
                            person,
                            PersonName {
                                name: name.clone(),
                                stamp,
                                previous,
                            },
                        );
                        out.push(Effect::Changed);
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::types::DeviceCert;

    /// Folds events in as a peer would, and returns the authors of the messages they made.
    fn feed(st: &mut RoomState, room: &SecretKey, events: &[(&SecretKey, EventBody)]) -> Vec<String> {
        let id = room.public();
        let mut authors = Vec::new();
        for (key, body) in events {
            let event = Event {
                ts: 1,
                body: body.clone(),
            };
            let seq = st.head(&key.public());
            let ev = SignedEvent::create(&id, key, seq, &event).unwrap();
            let Check::New(event) = st.check(&id, &ev).unwrap() else {
                panic!("not accepted");
            };
            for effect in st.reduce(&ev, &event, u64::MAX) {
                if let Effect::Message(m) = effect {
                    if m.kind == "text" {
                        authors.push(m.author);
                    }
                }
            }
        }
        authors
    }

    #[test]
    fn an_owner_cannot_speak_as_a_member() {
        let room = SecretKey::generate();
        let (owner, victim, fake, phone) = (
            SecretKey::generate(),
            SecretKey::generate(),
            SecretKey::generate(),
            SecretKey::generate(),
        );
        let mut st = RoomState::new(Status::Joined, "r".into(), None);
        let say = |text: &str| EventBody::Message {
            channel: 7,
            text: text.into(),
        };
        let device = |key: &SecretKey| EventBody::AdmitDevice {
            device: key.public(),
            person: victim.public(),
            name: "Victim".into(),
        };
        let authors = feed(
            &mut st,
            &room,
            &[
                (&room, EventBody::RoomMeta { name: "r".into(), owner: owner.public() }),
                (&room, EventBody::Channel { id: 7, kind: ChannelKind::Text, name: "general".into() }),
                (&room, EventBody::Admit { member: victim.public(), name: "Victim".into() }),
                // The owner's own device, passed off as the victim's. It cannot show a
                // certificate, or only one it signed itself.
                (&room, device(&fake)),
                (&fake, EventBody::Cert { cert: DeviceCert::create(&fake, fake.public()) }),
                (&fake, say("as the victim?")),
                (&fake, EventBody::Profile { name: "Renamed".into() }),
                // A real second device of the victim says nothing before its certificate.
                (&room, device(&phone)),
                (&phone, EventBody::Cert { cert: DeviceCert::create(&victim, phone.public()) }),
                (&phone, say("really me")),
            ],
        );
        assert_eq!(authors, [fake.public().to_string(), victim.public().to_string()]);
        assert_eq!(st.names[&victim.public()].name, "Victim");
        // Still counted and removed with the person it was admitted as.
        assert_eq!(st.devices_of(&victim.public()).len(), 3);
        assert_eq!(st.claimed_of(&fake.public()), victim.public());
    }
}
