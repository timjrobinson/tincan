//! Signed events, wire messages and the JSON views handed to the UI.

use anyhow::{bail, ensure, Result};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

pub type RoomId = PublicKey;
pub type ChannelId = u32;

pub const MAX_NAME_LEN: usize = 32;
pub const MAX_TEXT_LEN: usize = 8000;
pub const MAX_MEMBERS: usize = 32;

const SIGN_DOMAIN: &[u8] = b"tincan-event-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelKind {
    Text,
    Voice,
}

/// What an event says. New variants must only ever be appended: the encoding is positional.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum EventBody {
    /// Room key only. Names the room and its owner.
    RoomMeta { name: String, owner: PublicKey },
    /// Room key only. Creates a channel, or renames it if the id exists.
    Channel {
        id: ChannelId,
        kind: ChannelKind,
        name: String,
    },
    /// Room key only. This signed event is the member's proof of membership.
    Admit { member: PublicKey, name: String },
    /// Room key only. Revokes a membership. `upto` is the first sequence number of the
    /// member's own events that no longer counts.
    Remove { member: PublicKey, upto: u64 },
    /// Members only.
    Message { channel: ChannelId, text: String },
    /// Members only. Changes the author's display name.
    Profile { name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    /// Author's wall clock, milliseconds since the Unix epoch.
    pub ts: u64,
    pub body: EventBody,
}

/// An event in a room's log. Each author numbers their own events from 0 without gaps, which
/// is what lets two peers work out what the other is missing from a short list of counters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedEvent {
    pub author: PublicKey,
    pub seq: u64,
    pub payload: Vec<u8>,
    pub sig: Signature,
}

fn signing_bytes(room: &RoomId, author: &PublicKey, seq: u64, payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(SIGN_DOMAIN.len() + 72 + payload.len());
    buf.extend_from_slice(SIGN_DOMAIN);
    buf.extend_from_slice(room.as_bytes());
    buf.extend_from_slice(author.as_bytes());
    buf.extend_from_slice(&seq.to_le_bytes());
    buf.extend_from_slice(payload);
    buf
}

impl SignedEvent {
    pub fn create(room: &RoomId, key: &SecretKey, seq: u64, event: &Event) -> Result<Self> {
        let payload = postcard::to_stdvec(event)?;
        let author = key.public();
        let sig = key.sign(&signing_bytes(room, &author, seq, &payload));
        Ok(Self {
            author,
            seq,
            payload,
            sig,
        })
    }

    /// Checks the signature and the size limits, and returns the decoded event.
    pub fn verify(&self, room: &RoomId) -> Result<Event> {
        ensure!(self.payload.len() <= MAX_TEXT_LEN * 4 + 256, "event too large");
        self.author
            .verify(
                &signing_bytes(room, &self.author, self.seq, &self.payload),
                &self.sig,
            )
            .map_err(|_| anyhow::anyhow!("bad event signature"))?;
        let event: Event = postcard::from_bytes(&self.payload)?;
        match &event.body {
            EventBody::RoomMeta { name, .. }
            | EventBody::Channel { name, .. }
            | EventBody::Admit { name, .. }
            | EventBody::Profile { name } => check_name(name)?,
            EventBody::Message { text, .. } => {
                ensure!(
                    !text.is_empty() && text.chars().count() <= MAX_TEXT_LEN,
                    "bad message length"
                )
            }
            EventBody::Remove { .. } => {}
        }
        Ok(event)
    }

    /// Verifies that this is the room's admission of `member`.
    pub fn verify_admit(&self, room: &RoomId, member: &PublicKey) -> Result<()> {
        ensure!(self.author == *room, "admission not signed by the room");
        match self.verify(room)?.body {
            EventBody::Admit { member: m, .. } if m == *member => Ok(()),
            _ => bail!("not an admission for this peer"),
        }
    }
}

pub fn check_name(name: &str) -> Result<()> {
    let n = name.trim().chars().count();
    ensure!(n >= 1 && name.chars().count() <= MAX_NAME_LEN, "name must be 1-{MAX_NAME_LEN} characters");
    ensure!(!name.chars().any(|c| c.is_control()), "name contains control characters");
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Wire protocol

pub const ALPN_PEER: &[u8] = b"tincan/peer/1";
pub const ALPN_JOIN: &[u8] = b"tincan/join/1";
pub const MAX_FRAME: usize = 1024 * 1024;

/// Member to member, on one stream of a connection scoped to a single room.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PeerMsg {
    /// First frame in each direction: which room, and proof that the sender belongs to it.
    Hello { room: RoomId, admit: SignedEvent },
    /// For each author, the next sequence number the sender is missing.
    Have { heads: Vec<(PublicKey, u64)> },
    Events(Vec<SignedEvent>),
    /// The sender's voice state in this room. Never stored or forwarded.
    Voice {
        channel: Option<ChannelId>,
        muted: bool,
    },
}

/// Sent by someone who wants in, to the room's own endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum JoinReply {
    /// Sent straight away; the request is now waiting for the owner.
    Info { room_name: String },
    Approved {
        admit: SignedEvent,
        owner: PublicKey,
        room_name: String,
    },
    Denied,
}

/// Voice datagram: `[VOICE_TAG][seq: u32 le][opus frame]`.
pub const VOICE_TAG: u8 = 1;

// ---------------------------------------------------------------------------------------
// Views for the UI. Keys are hex strings.

#[derive(Debug, Clone, Serialize)]
pub struct ProfileView {
    pub id: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelView {
    pub id: ChannelId,
    pub kind: ChannelKind,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemberView {
    pub id: String,
    pub name: String,
    /// False once removed. Kept so old messages still show a name.
    pub active: bool,
    pub online: bool,
    pub is_owner: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct JoinRequestView {
    pub id: String,
    pub name: String,
    pub ts: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceParticipant {
    pub id: String,
    pub channel: ChannelId,
    pub muted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoomView {
    /// Also the invite code.
    pub id: String,
    pub name: String,
    /// `joined`, `pending`, `denied` or `removed`.
    pub status: String,
    pub is_owner: bool,
    pub channels: Vec<ChannelView>,
    pub members: Vec<MemberView>,
    /// Only populated for the owner.
    pub join_requests: Vec<JoinRequestView>,
    pub voice: Vec<VoiceParticipant>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageView {
    pub id: String,
    pub channel: ChannelId,
    pub author: String,
    pub ts: u64,
    /// `text` or `system`.
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StateView {
    pub me: ProfileView,
    pub rooms: Vec<RoomView>,
    /// The voice channel this client is in, if any.
    pub voice: Option<MyVoiceView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MyVoiceView {
    pub room: String,
    pub channel: ChannelId,
    pub muted: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiEvent {
    Profile { me: ProfileView },
    Room { room: RoomView },
    RoomRemoved { room_id: String },
    Message { room_id: String, message: MessageView },
    MyVoice { voice: Option<MyVoiceView> },
}
