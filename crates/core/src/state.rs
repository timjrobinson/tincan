//! A room's state, derived by folding its event log.

use std::collections::HashMap;

use anyhow::{bail, ensure, Result};
use iroh::PublicKey;

use crate::{
    store::JoinRequestRow,
    types::{
        ChannelKind, ChannelView, Event, EventBody, MessageView, RoomId, SignedEvent,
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

#[derive(Debug, Clone)]
pub struct Member {
    pub name: String,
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
    /// In order of admission.
    pub members: Vec<(PublicKey, Member)>,
    /// Each member's most recent admission event.
    pub admits: HashMap<PublicKey, SignedEvent>,
    pub join_requests: Vec<JoinRequestRow>,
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

    pub fn active_count(&self) -> usize {
        self.members.iter().filter(|(_, m)| m.active).count()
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
            EventBody::Admit { member, name } => {
                // Keep the newest: someone let back in replays their earlier admissions too.
                if self.admits.get(member).is_none_or(|a| a.seq <= ev.seq) {
                    self.admits.insert(*member, ev.clone());
                }
                match self.member_mut(member) {
                    Some(m) => {
                        m.active = true;
                        if let Some(cutoff) = m.cutoff.take() {
                            m.min_seq = cutoff;
                        }
                    }
                    None => self.members.push((
                        *member,
                        Member {
                            name: name.clone(),
                            active: true,
                            cutoff: None,
                            min_seq: 0,
                        },
                    )),
                }
                if let Some(channel) = self.notice_channel() {
                    out.push(Effect::Message(MessageView {
                        id,
                        channel,
                        author: member.to_string(),
                        ts,
                        kind: "system".into(),
                        text: "joined".into(),
                    }));
                }
                out.push(Effect::Admitted(*member));
            }
            EventBody::Remove { member, upto } => {
                // Whatever of theirs the owner had not seen when removing them is discarded
                // everywhere, so every peer ends up with the same log for them.
                let head = self.head(member);
                let upto = *upto;
                if let Some(m) = self.member_mut(member) {
                    if m.active {
                        m.active = false;
                        m.cutoff = Some(upto);
                        if head > upto {
                            self.heads.insert(*member, upto);
                            out.push(Effect::Trim {
                                member: *member,
                                from: upto,
                            });
                        }
                        if let Some(channel) = self.notice_channel() {
                            out.push(Effect::Message(MessageView {
                                id,
                                channel,
                                author: member.to_string(),
                                ts,
                                kind: "system".into(),
                                text: "removed".into(),
                            }));
                        }
                        out.push(Effect::Removed(*member));
                    }
                }
            }
            EventBody::Message { channel, text } => {
                let is_text = self
                    .channels
                    .iter()
                    .any(|c| c.id == *channel && c.kind == ChannelKind::Text);
                if is_text {
                    out.push(Effect::Message(MessageView {
                        id,
                        channel: *channel,
                        author: ev.author.to_string(),
                        ts,
                        kind: "text".into(),
                        text: text.clone(),
                    }));
                }
            }
            EventBody::Profile { name } => {
                if let Some(m) = self.member_mut(&ev.author) {
                    m.name = name.clone();
                    out.push(Effect::Changed);
                }
            }
        }
        out
    }
}
