//! Signed events, wire messages and the JSON views handed to the UI.

use anyhow::{bail, ensure, Result};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

pub type RoomId = PublicKey;
pub type ChannelId = u32;

pub const MAX_NAME_LEN: usize = 32;
pub const MAX_TEXT_LEN: usize = 8000;
pub const MAX_MEMBERS: usize = 32;
/// How many devices one person may have in a room.
pub const MAX_DEVICES: usize = 5;
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// Images are named by the BLAKE3 hash of their bytes.
pub type BlobHash = [u8; 32];

const SIGN_DOMAIN: &[u8] = b"tincan-event-v1";
const DEVICE_DOMAIN: &[u8] = b"tincan-device-v1";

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
    /// Members only. A picture with an optional caption. Only its hash is in the log; the
    /// bytes are fetched from whichever member has them.
    Image {
        channel: ChannelId,
        hash: BlobHash,
        size: u32,
        width: u32,
        height: u32,
        text: String,
    },
    /// Room key only. Like `Admit`, for a device that showed it belongs to `person`: everything
    /// it writes counts as theirs. `name` is only used if the room has no name for them yet.
    AdmitDevice {
        device: PublicKey,
        person: PublicKey,
        name: String,
    },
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
            | EventBody::AdmitDevice { name, .. }
            | EventBody::Profile { name } => check_name(name)?,
            EventBody::Image { text, size, .. } => {
                ensure!(text.chars().count() <= MAX_TEXT_LEN, "bad caption length");
                ensure!(
                    *size > 0 && *size as usize <= MAX_IMAGE_BYTES,
                    "bad image size"
                );
            }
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

    /// Verifies that this is the room's admission of the device `member`.
    pub fn verify_admit(&self, room: &RoomId, member: &PublicKey) -> Result<()> {
        ensure!(self.author == *room, "admission not signed by the room");
        match self.verify(room)?.body {
            EventBody::Admit { member: m, .. } | EventBody::AdmitDevice { device: m, .. }
                if m == *member =>
            {
                Ok(())
            }
            _ => bail!("not an admission for this peer"),
        }
    }
}

/// A person's statement that `device` is one of theirs, signed with their profile key. All of
/// a person's devices hold that key, so any of them can link another.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceCert {
    pub person: PublicKey,
    pub device: PublicKey,
    pub sig: Signature,
}

fn device_bytes(person: &PublicKey, device: &PublicKey) -> Vec<u8> {
    [DEVICE_DOMAIN, person.as_bytes(), device.as_bytes()].concat()
}

impl DeviceCert {
    pub fn create(profile: &SecretKey, device: PublicKey) -> Self {
        let person = profile.public();
        Self {
            person,
            device,
            sig: profile.sign(&device_bytes(&person, &device)),
        }
    }

    /// Checks that `device`, the key the other end of a connection proved it holds, belongs
    /// to the person named.
    pub fn verify(&self, device: &PublicKey) -> Result<()> {
        ensure!(self.device == *device, "certificate is for another device");
        self.person
            .verify(&device_bytes(&self.person, &self.device), &self.sig)
            .map_err(|_| anyhow::anyhow!("bad device certificate"))
    }
}

/// The image formats the app shows. Decided from the bytes, never from what a peer claims.
pub fn image_mime(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim();
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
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
pub const ALPN_LINK: &[u8] = b"tincan/link/1";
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

/// Asks for an image, on a stream of its own on a member connection. The answer is a
/// `BlobReply` frame, followed when found by the bytes and the end of the stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobRequest {
    pub hash: BlobHash,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BlobReply {
    Found { size: u64 },
    Missing,
}

/// Sent by someone who wants in, to the room's own endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub name: String,
    /// Present when this is another device of someone, who may already be a member.
    pub cert: Option<DeviceCert>,
}

/// What version 0.1 sent. It ignores the extra field of the current form.
#[derive(Deserialize)]
struct JoinRequestV1 {
    name: String,
}

impl JoinRequest {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if let Ok(req) = postcard::from_bytes::<JoinRequest>(bytes) {
            return Ok(req);
        }
        let old: JoinRequestV1 = postcard::from_bytes(bytes)?;
        Ok(Self {
            name: old.name,
            cert: None,
        })
    }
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

/// Between two devices of one person, on `tincan/link/1`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LinkMsg {
    /// A new device presenting the one-time code it was shown. Answered with `Grant` or
    /// `Refused`.
    Claim { token: [u8; 16] },
    /// The profile key, which makes the new device one of this person's.
    Grant { profile: [u8; 32] },
    Refused,
    /// First frame each way on a lasting connection. The person's first device is its own
    /// proof; the others show a certificate.
    Hello { cert: Option<DeviceCert> },
    State(ProfileState),
}

/// What a person's devices keep the same between them. Each part is last-writer-wins.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileState {
    pub name: Option<(String, u64)>,
    /// Room, whether the person wants to be in it, and when that was decided.
    pub rooms: Vec<(RoomId, bool, u64)>,
    pub devices: Vec<PublicKey>,
}

/// Voice datagram: `[VOICE_TAG][seq: u32 le][opus frame]`.
pub const VOICE_TAG: u8 = 1;

// ---------------------------------------------------------------------------------------
// Views for the UI. Keys are hex strings.

#[derive(Debug, Clone, Serialize)]
pub struct ProfileView {
    /// The person: the same on all of their devices.
    pub id: String,
    /// This device.
    pub device: String,
    pub name: Option<String>,
    /// How many devices share this profile, this one included.
    pub devices: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelView {
    pub id: ChannelId,
    pub kind: ChannelKind,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemberView {
    /// The person. Their devices are not listed separately.
    pub id: String,
    pub name: String,
    /// False once removed. Kept so old messages still show a name.
    pub active: bool,
    /// At least one of their devices is connected.
    pub online: bool,
    pub is_owner: bool,
    pub devices: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct JoinRequestView {
    /// The device asking. Approve or deny with this.
    pub id: String,
    /// Who it says it belongs to (checked); the same as `id` for a first device.
    pub person: String,
    pub name: String,
    pub ts: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceParticipant {
    /// The device that is in the channel.
    pub id: String,
    /// The person it belongs to.
    pub member: String,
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
    /// This device holds the room key.
    pub is_owner: bool,
    /// The room belongs to this person, perhaps through another of their devices.
    pub mine: bool,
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
    pub image: Option<ImageView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImageView {
    pub hash: String,
    pub width: u32,
    pub height: u32,
    pub size: u32,
    /// Whether the bytes have arrived yet.
    pub available: bool,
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
    /// An image that was missing has arrived.
    Image { room_id: String, hash: String },
    MyVoice { voice: Option<MyVoiceView> },
}
