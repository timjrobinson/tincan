//! A room's state, derived by folding its event log.
//!
//! Pure: no clock, no storage, no JSON. `check` decides whether an event may be added
//! right now; `reduce` folds it in and says what followed from it (`Effect`). The same
//! fold rebuilds the state from disk (`replay`), so what comes out of it must not depend
//! on the order events arrived in, only on each author's own order and on the room's
//! events coming before the members' they make acceptable.

use std::collections::HashMap;

use anyhow::{bail, ensure, Result};
use serde::Serialize;

use crate::{
    event::{shown_name, ChannelKind, Event, EventBody, SignedEvent},
    ids::{Author, BlobHash, ChannelId, DeviceId, PersonId, RoomId},
    wire::JoinAsk,
};

/// Where this device stands with a room. Not derived from the log: it is what the join
/// protocol and the log's effects on us have come to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "RoomStatus"))]
#[serde(rename_all = "lowercase")]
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

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => Status::Pending,
            "joined" => Status::Joined,
            "denied" => Status::Denied,
            "removed" => Status::Removed,
            _ => return None,
        })
    }
}

impl PartialEq<&str> for Status {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<&str> for MessageKind {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Channel {
    pub id: ChannelId,
    pub kind: ChannelKind,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum MessageKind {
    /// Something a member wrote.
    Text,
    /// A notice derived from a room event: `text` is `joined` or `removed`, about `person`.
    System,
}

impl MessageKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            MessageKind::Text => "text",
            MessageKind::System => "system",
        }
    }
}

impl std::fmt::Display for MessageKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A line in a conversation, as an event gave rise to it.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// The event it came from: these two are its identity. For a notice the author is
    /// the room.
    pub author: Author,
    pub seq: u64,
    pub channel: ChannelId,
    /// Whose it is: the person the writing device has proved it belongs to, or for a
    /// notice the person it is about.
    pub person: PersonId,
    /// When to show it: the author's clock, but never later than `now` was when the event
    /// was folded in, nor earlier than the author's message before it.
    pub ts: u64,
    pub kind: MessageKind,
    pub text: String,
    pub image: Option<Image>,
}

impl Message {
    pub fn id(&self) -> String {
        format!("{}:{}", self.author, self.seq)
    }
}

/// A picture a message shows. Sizes are clamped; `thumb` is empty if there is no preview.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub hash: BlobHash,
    pub width: u32,
    pub height: u32,
    pub size: u32,
    pub thumb: Vec<u8>,
}

/// The largest width or height a picture is given room for.
pub const MAX_IMAGE_EDGE: u32 = 16384;

/// One admitted device. Sequence numbers, removal and connections are all per device; names
/// and what the interface shows are per person.
#[derive(Debug, Clone)]
pub struct Member {
    /// Who the device belongs to, by its admission. For a person's first device, itself.
    pub person: PersonId,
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
    /// The device the room was made on.
    pub owner: Option<DeviceId>,
    /// Next expected sequence number per author.
    pub heads: HashMap<Author, u64>,
    pub channels: Vec<Channel>,
    /// Devices, in order of admission.
    pub members: Vec<(DeviceId, Member)>,
    /// Display name per person.
    pub names: HashMap<PersonId, PersonName>,
    /// Each member's most recent admission event.
    pub admits: HashMap<DeviceId, SignedEvent>,
    /// Who is waiting for the owner to let them in. Not from the log: kept here because
    /// it is decided together with membership, under the same lock.
    pub join_requests: Vec<JoinAsk>,
    /// When each author's last message was shown, so that their next is not shown before it.
    last_ts: HashMap<Author, u64>,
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

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Message(Message),
    /// Forget what `member` wrote from `from` onwards.
    Trim {
        member: DeviceId,
        from: u64,
    },
    Admitted(DeviceId),
    Removed(DeviceId),
    /// Something other than a message changed.
    Changed,
}

impl RoomState {
    pub fn new(status: Status, name: String, owner: Option<DeviceId>) -> Self {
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
            last_ts: HashMap::new(),
        }
    }

    /// Folds in an event read back from the store, where it was checked on the way in.
    /// One that no longer decodes is skipped.
    pub fn fold(&mut self, ev: &SignedEvent, now: u64) -> Vec<Effect> {
        match postcard::from_bytes::<Event>(&ev.payload) {
            Ok(event) => self.reduce(ev, &event, now),
            Err(_) => Vec::new(),
        }
    }

    pub fn is_text_channel(&self, id: ChannelId) -> bool {
        self.channels
            .iter()
            .any(|c| c.id == id && c.kind == ChannelKind::Text)
    }

    pub fn is_voice_channel(&self, id: ChannelId) -> bool {
        self.channels
            .iter()
            .any(|c| c.id == id && c.kind == ChannelKind::Voice)
    }

    /// The first sequence number of a device's log that we could still take: the head, or
    /// for someone removed with nothing left to come, none at all.
    pub fn wanted_from(&self, device: &DeviceId) -> Option<u64> {
        let head = self.head(&device.as_author());
        match self.member(device).and_then(|m| m.cutoff) {
            Some(cutoff) if head >= cutoff => None,
            _ => Some(head),
        }
    }

    pub fn head(&self, author: &Author) -> u64 {
        self.heads.get(author).copied().unwrap_or(0)
    }

    pub fn member(&self, id: &DeviceId) -> Option<&Member> {
        self.members.iter().find(|(k, _)| k == id).map(|(_, m)| m)
    }

    fn member_mut(&mut self, id: &DeviceId) -> Option<&mut Member> {
        self.members
            .iter_mut()
            .find(|(k, _)| k == id)
            .map(|(_, m)| m)
    }

    pub fn is_active(&self, id: &DeviceId) -> bool {
        self.member(id).is_some_and(|m| m.active)
    }

    /// Whose words a device's are: the person it has proved it belongs to. A device that
    /// has not, or that we have no admission for, speaks only for itself.
    pub fn person_of(&self, device: &DeviceId) -> PersonId {
        self.member(device)
            .filter(|m| m.proven)
            .map_or(PersonId::of_first_device(*device), |m| m.person)
    }

    /// Who the device's admission says it belongs to, proved or not. For grouping, counting
    /// and removing devices, and for ignoring: never for whose name goes on a message.
    pub fn claimed_of(&self, device: &DeviceId) -> PersonId {
        self.member(device)
            .map_or(PersonId::of_first_device(*device), |m| m.person)
    }

    /// The person's devices that are currently admitted.
    pub fn devices_of(&self, person: &PersonId) -> Vec<DeviceId> {
        self.members
            .iter()
            .filter(|(_, m)| m.active && m.person == *person)
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn person_active(&self, person: &PersonId) -> bool {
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

    fn admit(&mut self, device: &DeviceId, person: &PersonId, name: &str) {
        match self.member_mut(device) {
            Some(m) => {
                m.active = true;
                m.proven = person.is_device(device) || (m.proven && m.person == *person);
                m.person = *person;
                if let Some(cutoff) = m.cutoff.take() {
                    m.min_seq = cutoff;
                }
            }
            None => self.members.push((
                *device,
                Member {
                    person: *person,
                    proven: person.is_device(device),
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
        // The head is one past the last event, so that number can never be held.
        ensure!(ev.seq < u64::MAX, "sequence number out of range");
        let from_room = ev.author.is_room(room);
        if let Some(device) = ev.author.device_in(room) {
            let Some(member) = self.member(&device) else {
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
        ensure!(
            room_only == from_room,
            "event type not allowed for this author"
        );
        Ok(Check::New(event))
    }

    /// Folds an accepted event into the state. Also used, ignoring the effects, to rebuild
    /// the state from the stored log.
    pub fn reduce(&mut self, ev: &SignedEvent, event: &Event, now: u64) -> Vec<Effect> {
        self.heads.insert(ev.author, ev.seq.saturating_add(1));
        let ts = event.ts.min(now);
        let notice = |channel: ChannelId, person: PersonId, text: &str| {
            Effect::Message(Message {
                author: ev.author,
                seq: ev.seq,
                channel,
                person,
                ts,
                kind: MessageKind::System,
                text: text.into(),
                image: None,
            })
        };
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
                    None => self.channels.push(Channel {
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
                    } => (device, *person, name),
                    // Admitted as nobody else's: its own person.
                    EventBody::Admit { member, name } => {
                        (member, PersonId::of_first_device(*member), name)
                    }
                    _ => unreachable!(),
                };
                // Keep the newest: someone let back in replays their earlier admissions too.
                if self.admits.get(device).is_none_or(|a| a.seq <= ev.seq) {
                    self.admits.insert(*device, ev.clone());
                }
                // Another device of someone already here is not news.
                let arrived = !self.person_active(&person);
                self.admit(device, &person, &shown_name(name));
                if let Some(channel) = self.notice_channel().filter(|_| arrived) {
                    out.push(notice(channel, person, "joined"));
                }
                out.push(Effect::Admitted(*device));
            }
            EventBody::Remove { member, upto } => {
                // Whatever of theirs the owner had not seen when removing them is discarded
                // everywhere, so every peer ends up with the same log for them.
                let head = self.head(&member.as_author());
                let upto = *upto;
                let (was_active, lowered) = match self.member_mut(member) {
                    Some(m) if m.active => {
                        m.active = false;
                        m.cutoff = Some(upto);
                        (true, true)
                    }
                    // Removed already, and now more of what they wrote is to go ("remove and
                    // delete" after a plain removal). A cut-off only ever moves down.
                    Some(m) if m.cutoff.is_some_and(|c| upto < c) => {
                        m.cutoff = Some(upto);
                        (false, true)
                    }
                    _ => (false, false),
                };
                if lowered && head > upto {
                    self.heads.insert(member.as_author(), upto);
                    self.last_ts.remove(&member.as_author());
                    out.push(Effect::Trim {
                        member: *member,
                        from: upto,
                    });
                }
                if was_active {
                    // Said once, when the last of the person's devices goes.
                    let person = self.claimed_of(member);
                    let gone = !self.person_active(&person);
                    if let Some(channel) = self.notice_channel().filter(|_| gone) {
                        out.push(notice(channel, person, "removed"));
                    }
                    out.push(Effect::Removed(*member));
                } else if lowered {
                    out.push(Effect::Changed);
                }
            }
            EventBody::Message { channel, .. }
            | EventBody::Image { channel, .. }
            | EventBody::ImageV2 { channel, .. } => {
                let (text, image) = match &event.body {
                    EventBody::Image {
                        hash,
                        size,
                        width,
                        height,
                        text,
                        ..
                    } => (text, Some((hash, size, width, height, &[][..]))),
                    EventBody::ImageV2 {
                        hash,
                        size,
                        width,
                        height,
                        text,
                        thumb,
                        ..
                    } => (text, Some((hash, size, width, height, &thumb[..]))),
                    EventBody::Message { text, .. } => (text, None),
                    _ => unreachable!(),
                };
                // Not before the author's last one, whatever their clock says now; and
                // still never in the future.
                let ts = ts.max(self.last_ts.get(&ev.author).copied().unwrap_or(0).min(now));
                self.last_ts.insert(ev.author, ts);
                // Whether or not the channel is known yet: the event that makes it may
                // simply not have arrived, and nothing comes back to this one when it does.
                out.push(Effect::Message(Message {
                    author: ev.author,
                    seq: ev.seq,
                    channel: *channel,
                    person: self.person_of(&ev.author.as_device()),
                    ts,
                    kind: MessageKind::Text,
                    text: text.clone(),
                    image: image.map(|(hash, size, width, height, thumb)| Image {
                        hash: *hash,
                        width: (*width).clamp(1, MAX_IMAGE_EDGE),
                        height: (*height).clamp(1, MAX_IMAGE_EDGE),
                        size: *size,
                        thumb: thumb.to_vec(),
                    }),
                }));
            }
            EventBody::Cert { cert } => {
                let device = ev.author.as_device();
                if let Some(m) = self.member_mut(&device) {
                    if !m.proven && cert.person == m.person && cert.verify(&device).is_ok() {
                        m.proven = true;
                        out.push(Effect::Changed);
                    }
                }
            }
            EventBody::Profile { name } => {
                let name = &shown_name(name);
                let device = ev.author.as_device();
                if self.member(&device).is_some() {
                    let person = self.person_of(&device);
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
    use crate::event::DeviceCert;

    fn room_id(key: &SecretKey) -> RoomId {
        RoomId::from_key(key.public())
    }

    fn device(key: &SecretKey) -> DeviceId {
        DeviceId::from_key(key.public())
    }

    fn person(key: &SecretKey) -> PersonId {
        PersonId::from_key(key.public())
    }

    /// Folds events in as a peer would, and returns the authors of the messages they made.
    fn feed(
        st: &mut RoomState,
        room: &SecretKey,
        events: &[(&SecretKey, EventBody)],
    ) -> Vec<String> {
        let id = room_id(room);
        let mut authors = Vec::new();
        for (key, body) in events {
            let event = Event {
                ts: 1,
                body: body.clone(),
            };
            let seq = st.head(&Author::from_key(key.public()));
            let ev = SignedEvent::create(&id, key, seq, &event).unwrap();
            let Check::New(event) = st.check(&id, &ev).unwrap() else {
                panic!("not accepted");
            };
            for effect in st.reduce(&ev, &event, u64::MAX) {
                if let Effect::Message(m) = effect {
                    if m.kind == MessageKind::Text {
                        authors.push(m.person.to_string());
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
        let as_victim = |key: &SecretKey| EventBody::AdmitDevice {
            device: device(key),
            person: person(&victim),
            name: "Victim".into(),
        };
        let authors = feed(
            &mut st,
            &room,
            &[
                (
                    &room,
                    EventBody::RoomMeta {
                        name: "r".into(),
                        owner: device(&owner),
                    },
                ),
                (
                    &room,
                    EventBody::Channel {
                        id: 7,
                        kind: ChannelKind::Text,
                        name: "general".into(),
                    },
                ),
                (
                    &room,
                    EventBody::Admit {
                        member: device(&victim),
                        name: "Victim".into(),
                    },
                ),
                // The owner's own device, passed off as the victim's. It cannot show a
                // certificate, or only one it signed itself.
                (&room, as_victim(&fake)),
                (
                    &fake,
                    EventBody::Cert {
                        cert: DeviceCert::create(&fake, device(&fake)),
                    },
                ),
                (&fake, say("as the victim?")),
                (
                    &fake,
                    EventBody::Profile {
                        name: "Renamed".into(),
                    },
                ),
                // A real second device of the victim says nothing before its certificate.
                (&room, as_victim(&phone)),
                (
                    &phone,
                    EventBody::Cert {
                        cert: DeviceCert::create(&victim, device(&phone)),
                    },
                ),
                (&phone, say("really me")),
            ],
        );
        assert_eq!(
            authors,
            [fake.public().to_string(), victim.public().to_string()]
        );
        assert_eq!(st.names[&person(&victim)].name, "Victim");
        // Still counted and removed with the person it was admitted as.
        assert_eq!(st.devices_of(&person(&victim)).len(), 3);
        assert_eq!(st.claimed_of(&device(&fake)), person(&victim));
    }

    /// Events reach a device in whatever order its peers send them, and at the next start
    /// they are read back in another (the room's first, then each author's). Each author's
    /// own order is all that is kept. The state has to come out the same every time.
    #[test]
    fn the_order_events_arrive_in_does_not_matter() {
        use rand::{seq::SliceRandom, Rng};
        let room = SecretKey::generate();
        let (ann, ben, phone) = (
            SecretKey::generate(),
            SecretKey::generate(),
            SecretKey::generate(),
        );
        let say = |text: &str| EventBody::Message {
            channel: 7,
            text: text.into(),
        };
        let rename = |name: &str| EventBody::Profile { name: name.into() };
        // (author, when the author's clock says it was written, what)
        let script: Vec<(&SecretKey, u64, EventBody)> = vec![
            (
                &room,
                1,
                EventBody::RoomMeta {
                    name: "r".into(),
                    owner: device(&ann),
                },
            ),
            (
                &room,
                2,
                EventBody::Channel {
                    id: 7,
                    kind: ChannelKind::Text,
                    name: "general".into(),
                },
            ),
            (
                &room,
                3,
                EventBody::Admit {
                    member: device(&ann),
                    name: "Ann".into(),
                },
            ),
            (
                &room,
                4,
                EventBody::Admit {
                    member: device(&ben),
                    name: "Ben".into(),
                },
            ),
            (
                &room,
                5,
                EventBody::AdmitDevice {
                    device: device(&phone),
                    person: person(&ann),
                    name: "Ann".into(),
                },
            ),
            (
                &room,
                6,
                EventBody::Channel {
                    id: 8,
                    kind: ChannelKind::Voice,
                    name: "Talk".into(),
                },
            ),
            (
                &room,
                7,
                EventBody::Channel {
                    id: 7,
                    kind: ChannelKind::Text,
                    name: "main".into(),
                },
            ),
            (&ann, 10, say("one")),
            (&ann, 30, rename("Annie")),
            (&ann, 31, say("two")),
            // Dated before the one above, written after it.
            (&ann, 5, say("three")),
            (
                &phone,
                9,
                EventBody::Cert {
                    cert: DeviceCert::create(&ann, device(&phone)),
                },
            ),
            (&phone, 20, say("from the phone")),
            // The same moment as Ann's own rename, and one later than both.
            (&phone, 30, rename("Anna")),
            (&phone, 40, rename("A.")),
            (&ben, 11, say("hi")),
            (&ben, 12, rename("Benny")),
            (&ben, 12, rename("Benjamin")),
            (&ben, 50, say("bye")),
        ];
        let mut next: HashMap<iroh::PublicKey, u64> = HashMap::new();
        let events: Vec<SignedEvent> = script
            .into_iter()
            .map(|(key, ts, body)| {
                let seq = next.entry(key.public()).or_insert(0);
                let ev =
                    SignedEvent::create(&room_id(&room), key, *seq, &Event { ts, body }).unwrap();
                *seq += 1;
                ev
            })
            .collect();

        // What the state comes to, and the messages it gave rise to, for one order of
        // arrival: `pick` says which author's next event is tried.
        let run = |pick: &mut dyn FnMut(usize) -> usize| {
            let mut st = RoomState::new(Status::Joined, "?".into(), None);
            let mut queues: Vec<Vec<&SignedEvent>> = Vec::new();
            for key in [&room, &ann, &ben, &phone] {
                queues.push(
                    events
                        .iter()
                        .filter(|ev| ev.author.key() == key.public())
                        .rev()
                        .collect(),
                );
            }
            let mut said = Vec::new();
            let mut stuck = 0;
            while queues.iter().any(|q| !q.is_empty()) {
                let at = pick(queues.len());
                let Some(ev) = queues[at].last().copied() else {
                    continue;
                };
                // Not acceptable yet (its author is not known to be a member): later.
                let Ok(Check::New(event)) = st.check(&room_id(&room), ev) else {
                    stuck += 1;
                    assert!(stuck < 10_000, "an event is never accepted");
                    continue;
                };
                queues[at].pop();
                for effect in st.reduce(ev, &event, 1_000) {
                    if let Effect::Message(m) = effect {
                        said.push((
                            m.author.to_string(),
                            m.seq,
                            m.person.to_string(),
                            m.kind,
                            m.text,
                            m.ts,
                        ));
                    }
                }
            }
            said.sort_by(|a, b| (&a.0, a.1, &a.4).cmp(&(&b.0, b.1, &b.4)));
            let mut heads: Vec<_> = st.heads.iter().map(|(k, v)| (k.to_string(), *v)).collect();
            heads.sort();
            let mut names: Vec<_> = st
                .names
                .iter()
                .map(|(k, n)| (k.to_string(), n.name.clone(), n.stamp))
                .collect();
            names.sort();
            let members: Vec<_> = st
                .members
                .iter()
                .map(|(k, m)| {
                    (
                        k.to_string(),
                        m.person.to_string(),
                        m.proven,
                        m.active,
                        m.cutoff,
                        m.min_seq,
                    )
                })
                .collect();
            let channels: Vec<_> = st.channels.iter().map(|c| (c.id, c.name.clone())).collect();
            format!(
                "{} {:?}\n{heads:?}\n{names:?}\n{members:?}\n{channels:?}\n{said:?}",
                st.name, st.owner
            )
        };

        // As at start: all of one author's, the room's first.
        let mut author = 0;
        let mut tries = 0;
        let rebuilt = run(&mut |n| {
            tries += 1;
            if tries % 64 == 0 {
                author += 1;
            }
            author % n
        });
        assert!(rebuilt.contains("Benjamin") && rebuilt.contains("A.") && rebuilt.contains("main"));
        let mut rng = rand::rng();
        for _ in 0..300 {
            // Some rounds favour one author heavily, which is what a single peer
            // catching us up looks like.
            let mut weights = [1usize, 1, 1, 1];
            weights.shuffle(&mut rng);
            if rng.random_bool(0.5) {
                weights[0] = 20;
            }
            let arrived = run(&mut |n| {
                let total: usize = weights[..n].iter().sum();
                let mut at = rng.random_range(0..total);
                (0..n)
                    .find(|i| match at.checked_sub(weights[*i]) {
                        Some(left) => {
                            at = left;
                            false
                        }
                        None => true,
                    })
                    .unwrap()
            });
            assert_eq!(arrived, rebuilt);
        }
    }
}
