//! Signed events, wire messages and the JSON views handed to the UI.

use std::collections::HashMap;

use anyhow::{bail, ensure, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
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
/// An image with more pixels than this is not handed to the interface: decoding it could
/// take hundreds of megabytes of memory however small the file is.
pub const MAX_IMAGE_PIXELS: u64 = 50_000_000;
/// The small preview that travels inside an image's event.
pub const MAX_THUMB_BYTES: usize = 12 * 1024;
pub const MAX_THUMB_EDGE: u32 = 256;
/// The part of an invite code after the room ID, which the owner can replace.
pub type InviteToken = [u8; 8];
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Members only. An `Image` with a small preview of it, shown until (or instead of) the
    /// real thing being fetched.
    ImageV2 {
        channel: ChannelId,
        hash: BlobHash,
        size: u32,
        width: u32,
        height: u32,
        text: String,
        thumb: Vec<u8>,
    },
    /// Members only. A device's proof that it belongs to the person its admission names,
    /// signed by that person's key. Until a device has posted it, what it writes counts as
    /// its own and nobody else's: the room's owner could otherwise admit a device of their
    /// own under someone's name and speak as them.
    Cert { cert: DeviceCert },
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
        ensure!(
            self.payload.len() <= MAX_TEXT_LEN * 4 + 256 + MAX_THUMB_BYTES,
            "event too large"
        );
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
            EventBody::Image { text, size, .. } | EventBody::ImageV2 { text, size, .. } => {
                ensure!(text.chars().count() <= MAX_TEXT_LEN, "bad caption length");
                ensure!(
                    *size > 0 && *size as usize <= MAX_IMAGE_BYTES,
                    "bad image size"
                );
                if let EventBody::ImageV2 { thumb, .. } = &event.body {
                    ensure!(thumb.len() <= MAX_THUMB_BYTES, "bad preview size");
                }
            }
            EventBody::Message { text, .. } => {
                ensure!(
                    !text.is_empty() && text.chars().count() <= MAX_TEXT_LEN,
                    "bad message length"
                )
            }
            EventBody::Remove { .. } | EventBody::Cert { .. } => {}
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// The width and height an image file says it has, read from its header without decoding it.
/// `None` if the header cannot be made sense of.
pub fn image_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let be16 = |at: usize| Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?) as u32);
    let le16 = |at: usize| Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?) as u32);
    let le24 = |at: usize| {
        let b = data.get(at..at + 3)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], 0]))
    };
    match image_mime(data)? {
        "image/png" => {
            if data.get(12..16)? != b"IHDR" {
                return None;
            }
            let w = u32::from_be_bytes(data.get(16..20)?.try_into().ok()?);
            let h = u32::from_be_bytes(data.get(20..24)?.try_into().ok()?);
            Some((w, h))
        }
        "image/gif" => Some((le16(6)?, le16(8)?)),
        "image/jpeg" => {
            // Walk the segments to the frame header, which is where the size is.
            let mut at = 2;
            loop {
                if *data.get(at)? != 0xff {
                    return None;
                }
                let marker = *data.get(at + 1)?;
                match marker {
                    // Padding, and markers that stand alone.
                    0xff => at += 1,
                    0x01 | 0xd0..=0xd8 => at += 2,
                    0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                        return Some((be16(at + 7)?, be16(at + 5)?));
                    }
                    // The picture data starts: there was no frame header before it.
                    0xd9 | 0xda => return None,
                    _ => at += 2 + be16(at + 2)? as usize,
                }
            }
        }
        "image/webp" => match data.get(12..16)? {
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            b"VP8 " => {
                if data.get(23..26)? != [0x9d, 0x01, 0x2a] {
                    return None;
                }
                Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff))
            }
            b"VP8L" => {
                if *data.get(20)? != 0x2f {
                    return None;
                }
                let bits = u32::from_le_bytes(data.get(21..25)?.try_into().ok()?);
                Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Whether an image is small enough, in pixels, to be decoded safely.
pub fn image_fits(data: &[u8], max_edge: u32, max_pixels: u64) -> bool {
    image_dimensions(data).is_some_and(|(w, h)| {
        w >= 1 && h >= 1 && w <= max_edge && h <= max_edge && w as u64 * h as u64 <= max_pixels
    })
}

/// A preview as the interface takes it, or nothing if it is not a small image.
pub fn thumb_url(thumb: &[u8]) -> Option<String> {
    if thumb.is_empty() || thumb.len() > MAX_THUMB_BYTES {
        return None;
    }
    let edge = MAX_THUMB_EDGE;
    if !image_fits(thumb, edge, edge as u64 * edge as u64) {
        return None;
    }
    Some(format!("data:{};base64,{}", image_mime(thumb)?, BASE64.encode(thumb)))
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
        /// What the sender is showing of its screen to the channel, if anything: a title.
        /// Version 0.4 neither sends nor reads this.
        stream: Option<String>,
    },
}

impl PeerMsg {
    /// Also reads the `Voice` of version 0.4, which stops after `muted`. (0.4 in turn reads
    /// ours: it does not mind the bytes after what it knows.)
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if let Ok(msg) = postcard::from_bytes::<PeerMsg>(bytes) {
            return Ok(msg);
        }
        let PeerMsgV4::Voice { channel, muted } = postcard::from_bytes(bytes)? else {
            bail!("bad peer message");
        };
        Ok(Self::Voice {
            channel,
            muted,
            stream: None,
        })
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
enum PeerMsgV4 {
    Hello { room: RoomId, admit: SignedEvent },
    Have { heads: Vec<(PublicKey, u64)> },
    Events(Vec<SignedEvent>),
    Voice { channel: Option<ChannelId>, muted: bool },
}

/// The one frame that asks to watch what a member is showing of their screen, on a stream
/// of its own on a member connection like a `BlobRequest` (which is 32 bytes, so the two
/// cannot be mistaken). The answer is a `WatchReply` frame and then, if it was `Ok`, video
/// until either side closes: `[len: u32 le][flags: u8][ts: u64 le, microseconds][len bytes]`
/// for each encoded frame, flag 1 marking one that can be decoded without those before it.
pub const WATCH_REQUEST: &[u8] = b"tincan/watch/1";
pub const VIDEO_KEY: u8 = 1;
/// More than any encoded frame should be.
pub const MAX_VIDEO_FRAME: usize = 8 * 1024 * 1024;
pub const MAX_STREAM_TITLE: usize = 80;
/// How many may watch one stream. Each is sent their own copy.
pub const MAX_VIEWERS: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WatchReply {
    /// Video follows, in this encoding. Only `h264` (Annex B) exists.
    Ok { codec: String },
    /// Not showing anything, or not to the one asking.
    No,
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
    /// The replaceable part of the invite code the joiner was given, if it had one.
    pub token: Option<InviteToken>,
}

/// What version 0.2 sent. Older versions ignore the fields that came after theirs.
#[derive(Deserialize)]
struct JoinRequestV2 {
    name: String,
    cert: Option<DeviceCert>,
}

/// What version 0.1 sent.
#[derive(Deserialize)]
struct JoinRequestV1 {
    name: String,
}

impl JoinRequest {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if let Ok(req) = postcard::from_bytes::<JoinRequest>(bytes) {
            return Ok(req);
        }
        if let Ok(old) = postcard::from_bytes::<JoinRequestV2>(bytes) {
            return Ok(Self {
                name: old.name,
                cert: old.cert,
                token: None,
            });
        }
        let old: JoinRequestV1 = postcard::from_bytes(bytes)?;
        Ok(Self {
            name: old.name,
            cert: None,
            token: None,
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
    /// Something only a chatroom's owner can do, asked of another of their devices. Answered
    /// with `Done`. Version 0.3 drops the connection on these two, so they are only sent to
    /// a device whose `State` came in the current form.
    Do {
        id: u64,
        room: RoomId,
        cmd: OwnerCmd,
    },
    Done { id: u64, error: Option<String> },
    /// The room-key events a device holds, sent when its count of them matches another's
    /// and its digest of them does not: somewhere the two differ.
    RoomLog { room: RoomId, events: Vec<SignedEvent> },
}

impl LinkMsg {
    /// Also reads the `State` of version 0.3, which stops after `devices`. (0.3 in turn
    /// reads ours: it does not mind the bytes after what it knows.)
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if let Ok(msg) = postcard::from_bytes::<LinkMsg>(bytes) {
            return Ok(msg);
        }
        let LinkMsgV3::State(old) = postcard::from_bytes(bytes)? else {
            bail!("bad link message");
        };
        Ok(Self::State(ProfileState {
            name: old.name,
            rooms: old.rooms,
            devices: old.devices,
            old: true,
            ..Default::default()
        }))
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
enum LinkMsgV3 {
    Claim { token: [u8; 16] },
    Grant { profile: [u8; 32] },
    Refused,
    Hello { cert: Option<DeviceCert> },
    State(ProfileStateV3),
}

#[derive(Deserialize)]
struct ProfileStateV3 {
    name: Option<(String, u64)>,
    rooms: Vec<(RoomId, bool, u64)>,
    devices: Vec<PublicKey>,
}

/// What a person's devices keep the same between them. Each part is last-writer-wins.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileState {
    pub name: Option<(String, u64)>,
    /// Room, whether the person wants to be in it, and when that was decided.
    pub rooms: Vec<(RoomId, bool, u64)>,
    pub devices: Vec<PublicKey>,
    /// The keys of the person's own chatrooms, so that any of their devices can act as the
    /// owner. Each is checked against the room ID it comes with.
    pub keys: Vec<(RoomId, [u8; 32])>,
    /// Who has asked the sending device to be let into the person's chatrooms.
    pub requests: Vec<(RoomId, Vec<JoinAsk>)>,
    /// From the device a chatroom was made on: the replaceable part of its invite code, and
    /// whether it is taking requests.
    pub gates: Vec<(RoomId, Option<InviteToken>, bool)>,
    /// Who has been turned away: when the list was last emptied, and who since, with when.
    pub declined: Vec<(RoomId, u64, Declined)>,
    /// Chatrooms whose join requests the sending device is taking in place of the device
    /// they were made on.
    pub hosting: Vec<RoomId>,
    /// For each chatroom the device holds the key of: how many room-key events it has, and
    /// a digest of their signatures.
    pub logs: Vec<(RoomId, u64, [u8; 32])>,
    /// Not sent: set when this was read from a device still on version 0.3.
    #[serde(skip)]
    pub old: bool,
}

/// People turned away from a chatroom, each with when.
pub type Declined = Vec<(PublicKey, u64)>;

/// A join request as the device that received it describes it to the person's others.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinAsk {
    pub requester: PublicKey,
    pub person: PublicKey,
    pub name: String,
    pub ts: u64,
}

/// The owner's actions that any of the owner's devices can take.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OwnerCmd {
    Approve { requester: PublicKey },
    Deny { requester: PublicKey },
    Remove { member: PublicKey, purge: bool },
    Channel { kind: ChannelKind, name: String },
    /// Two different room events were signed with the same number, by two of the owner's
    /// devices out of touch with each other. Members hold one or the other, so what both
    /// say is said again, after everything else, for everyone.
    Heal { a: SignedEvent, b: SignedEvent },
}

/// Voice datagram: `[VOICE_TAG][seq: u32 le][opus frame]`.
pub const VOICE_TAG: u8 = 1;
/// Presence datagram: `[PRESENCE_TAG][postcard VoiceNote]`. Passed from member to member in a
/// room too large for everyone to be connected to everyone. Version 0.2 ignores it.
pub const PRESENCE_TAG: u8 = 2;

const VOICE_DOMAIN: &[u8] = b"tincan-voice-v1";

/// A device saying which voice channel it is in, signed so that it can be passed on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceNote {
    pub device: PublicKey,
    pub channel: Option<ChannelId>,
    pub muted: bool,
    /// The device's clock, in milliseconds. Only compared with its own earlier notes.
    pub stamp: u64,
    pub sig: Signature,
}

impl VoiceNote {
    fn bytes(room: &RoomId, device: &PublicKey, channel: Option<ChannelId>, muted: bool, stamp: u64) -> Vec<u8> {
        let mut buf = [VOICE_DOMAIN, room.as_bytes(), device.as_bytes()].concat();
        buf.push(channel.is_some() as u8);
        buf.extend_from_slice(&channel.unwrap_or(0).to_le_bytes());
        buf.push(muted as u8);
        buf.extend_from_slice(&stamp.to_le_bytes());
        buf
    }

    pub fn create(room: &RoomId, key: &SecretKey, channel: Option<ChannelId>, muted: bool, stamp: u64) -> Self {
        let device = key.public();
        Self {
            device,
            channel,
            muted,
            stamp,
            sig: key.sign(&Self::bytes(room, &device, channel, muted, stamp)),
        }
    }

    pub fn verify(&self, room: &RoomId) -> Result<()> {
        self.device
            .verify(
                &Self::bytes(room, &self.device, self.channel, self.muted, self.stamp),
                &self.sig,
            )
            .map_err(|_| anyhow::anyhow!("bad voice note signature"))
    }
}

// ---------------------------------------------------------------------------------------
// Settings. Local to this device: nothing here is sent to anyone.

/// What the person has chosen. The limits that follow from it are in `Policy`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// For a metered or slow connection: fewer connections, small downloads only, and only
    /// the chatroom being looked at stays connected.
    pub data_saver: bool,
    /// The largest image fetched without being asked for, in bytes. 0: none.
    pub auto_image_bytes: u32,
    /// How much room received images may take, in megabytes. The oldest go first.
    pub image_cache_mb: u32,
    /// People (hex IDs) whose messages, images and voice this device does not take.
    pub ignored: Vec<String>,
    /// Chatrooms (hex IDs) that do not show as unread.
    pub muted_rooms: Vec<String>,
    /// How loud each person (hex ID) is in voice, in percent. Absent: 100. 0: silent.
    pub volumes: HashMap<String, u32>,
    /// Where voice is played and which microphone is used, as the shell names its sound
    /// devices. Empty: the system's default. The core only keeps these.
    pub audio_out: String,
    pub audio_in: String,
    /// How this device shows its screen: pictures are scaled down to this many lines if
    /// the screen has more (720, 1080, 1440 or 2160; 0 leaves it to the shell, which goes
    /// by whether the graphics card can encode), this many a second (30 or 60). The core
    /// only keeps these too.
    pub stream_height: u32,
    pub stream_fps: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            data_saver: false,
            auto_image_bytes: MAX_IMAGE_BYTES as u32,
            image_cache_mb: 2048,
            ignored: Vec::new(),
            muted_rooms: Vec::new(),
            volumes: HashMap::new(),
            audio_out: String::new(),
            audio_in: String::new(),
            stream_height: 0,
            stream_fps: 60,
        }
    }
}

impl Settings {
    /// Brings values from outside into range.
    pub fn tidy(&mut self) {
        self.auto_image_bytes = self.auto_image_bytes.min(MAX_IMAGE_BYTES as u32);
        self.image_cache_mb = self.image_cache_mb.clamp(50, 1024 * 1024);
        let id = |s: &String| from_hex::<32>(s).is_some();
        self.ignored.retain(id);
        self.ignored.truncate(1024);
        self.muted_rooms.retain(id);
        self.muted_rooms.truncate(1024);
        self.volumes.retain(|k, v| id(k) && *v != 100);
        for v in self.volumes.values_mut() {
            *v = (*v).min(200);
        }
        if ![720, 1080, 1440, 2160].contains(&self.stream_height) {
            self.stream_height = 0;
        }
        if self.stream_fps != 30 {
            self.stream_fps = 60;
        }
        for device in [&mut self.audio_out, &mut self.audio_in] {
            if device.len() > 512 {
                device.clear();
            }
        }
    }
}

/// The limits in force, worked out from the settings.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// Images up to this size are fetched as they are posted.
    pub auto_image_bytes: u32,
    /// ...unless they were posted longer ago than this (milliseconds).
    pub auto_image_age: u64,
    /// ...or the person posting has had this many bytes fetched for them in a day.
    pub person_daily_bytes: u64,
    pub cache_bytes: u64,
    /// Connections a room tries to have, and the most it accepts. A room with fewer devices
    /// than the first is a full mesh.
    pub peers_want: usize,
    pub peers_max: usize,
    /// How often heads are compared with every peer, in dial ticks.
    pub have_ticks: u32,
    /// Images served to one peer at a time, and the bytes it may ask of us: a burst, then a
    /// steady rate.
    pub serve_parallel: usize,
    pub serve_burst: u64,
    pub serve_rate: u64,
    /// Only the chatroom in front of the person stays connected.
    pub doze: bool,
}

impl Settings {
    pub fn policy(&self) -> Policy {
        const MB: u64 = 1024 * 1024;
        const DAY: u64 = 24 * 60 * 60 * 1000;
        let cache_bytes = self.image_cache_mb as u64 * MB;
        if self.data_saver {
            Policy {
                auto_image_bytes: self.auto_image_bytes.min(256 * 1024),
                auto_image_age: 3 * DAY,
                person_daily_bytes: 10 * MB,
                cache_bytes: cache_bytes.min(500 * MB),
                peers_want: 3,
                peers_max: 5,
                have_ticks: 60,
                serve_parallel: 1,
                serve_burst: 16 * MB,
                serve_rate: 32 * 1024,
                doze: true,
            }
        } else {
            Policy {
                auto_image_bytes: self.auto_image_bytes,
                auto_image_age: 30 * DAY,
                person_daily_bytes: 100 * MB,
                cache_bytes,
                peers_want: 12,
                peers_max: 24,
                have_ticks: 12,
                serve_parallel: 2,
                serve_burst: 64 * MB,
                serve_rate: 256 * 1024,
                doze: false,
            }
        }
    }
}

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
    /// The name they had before this one, and when they changed it (their clock).
    pub was: Option<String>,
    pub renamed_at: u64,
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
    /// Set while the device is showing its screen to the channel: what it calls it.
    pub stream: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoomView {
    pub id: String,
    /// What to give someone who should join: the ID, and the replaceable part after it if
    /// this device knows one.
    pub invite: String,
    /// The owner is taking join requests. Only meaningful for the owner.
    pub accepting: bool,
    /// How many declined people are being turned away without asking. Owner only.
    pub declined: usize,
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
    /// Not here and not being fetched: too big, too old or too many for the settings. It
    /// comes when asked for with `fetch_image`.
    pub held: bool,
    /// A small preview, as a `data:` address.
    pub thumb: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StateView {
    pub me: ProfileView,
    pub rooms: Vec<RoomView>,
    /// The voice channel this client is in, if any.
    pub voice: Option<MyVoiceView>,
    pub settings: Settings,
}

#[derive(Debug, Clone, Serialize)]
pub struct MyVoiceView {
    pub room: String,
    pub channel: ChannelId,
    pub muted: bool,
    /// Set while this device is showing its screen to the channel.
    pub stream: Option<String>,
    /// The people watching it.
    pub viewers: Vec<String>,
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
    Settings { settings: Settings },
    /// What the interface has loaded may be out of date: fetch it again.
    Resync,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_state_reads_across_versions() {
        #[derive(Serialize, Deserialize)]
        enum Old {
            _Hello,
            _Have,
            _Events,
            Voice { channel: Option<ChannelId>, muted: bool },
        }
        // What 0.4 sends stops after `muted`.
        let old = postcard::to_stdvec(&Old::Voice { channel: Some(3), muted: true }).unwrap();
        let PeerMsg::Voice { channel, muted, stream } = PeerMsg::decode(&old).unwrap() else {
            panic!("not a voice state");
        };
        assert_eq!((channel, muted, stream), (Some(3), true, None));
        // And 0.4 reads ours, not minding what follows.
        let new = postcard::to_stdvec(&PeerMsg::Voice {
            channel: Some(3),
            muted: false,
            stream: Some("A game".into()),
        })
        .unwrap();
        let Old::Voice { channel, muted } = postcard::from_bytes(&new).unwrap() else {
            panic!("not a voice state");
        };
        assert_eq!((channel, muted), (Some(3), false));
        // The request to watch can not be taken for a request for an image.
        assert!(postcard::from_bytes::<BlobRequest>(WATCH_REQUEST).is_err());
    }

    #[test]
    fn link_state_reads_across_versions() {
        #[derive(Serialize)]
        enum Old {
            _Claim,
            _Grant,
            _Refused,
            _Hello,
            State(Option<(String, u64)>, Vec<(RoomId, bool, u64)>, Vec<PublicKey>),
        }
        let room = SecretKey::generate();
        let rooms = vec![(room.public(), true, 7)];
        // What 0.3 sends stops after the devices.
        let old = postcard::to_stdvec(&Old::State(None, rooms.clone(), vec![])).unwrap();
        let LinkMsg::State(state) = LinkMsg::decode(&old).unwrap() else {
            panic!("not a state");
        };
        assert!(state.old && state.keys.is_empty());
        assert_eq!(state.rooms, rooms);
        // What we send, 0.3 reads as far as it knows.
        let new = postcard::to_stdvec(&LinkMsg::State(ProfileState {
            rooms: rooms.clone(),
            keys: vec![(room.public(), room.to_bytes())],
            ..Default::default()
        }))
        .unwrap();
        let LinkMsgV3::State(seen) = postcard::from_bytes(&new).unwrap() else {
            panic!("not a state");
        };
        assert_eq!(seen.rooms, rooms);
        let LinkMsg::State(state) = LinkMsg::decode(&new).unwrap() else {
            panic!("not a state");
        };
        assert!(!state.old && state.keys.len() == 1);
    }

    #[test]
    fn image_sizes_are_read_from_headers() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&[0, 0, 2, 128, 0, 0, 1, 224]);
        assert_eq!(image_dimensions(&png), Some((640, 480)));
        assert_eq!(image_dimensions(&png[..20]), None);

        let gif = b"GIF89a\x40\x01\xf0\x00rest";
        assert_eq!(image_dimensions(gif), Some((320, 240)));

        // An application segment, then a baseline frame header.
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0, 4, 1, 2, 0xff, 0xc0, 0, 11, 8, 0x01, 0xe0, 0x02, 0x80, 3,
        ];
        assert_eq!(image_dimensions(&jpeg), Some((640, 480)));
        // Picture data with no frame header before it.
        assert_eq!(image_dimensions(&[0xff, 0xd8, 0xff, 0xda, 0, 2]), None);

        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        webp.extend_from_slice(&[0x7f, 0x02, 0, 0xdf, 0x01, 0]);
        assert_eq!(image_dimensions(&webp), Some((640, 480)));

        assert!(image_fits(&png, u32::MAX, MAX_IMAGE_PIXELS));
        assert!(!image_fits(&png, 256, MAX_IMAGE_PIXELS));
        assert!(thumb_url(&png).is_none());
    }

    #[test]
    fn join_requests_of_every_version_decode() {
        #[derive(Serialize)]
        struct V1 {
            name: String,
        }
        #[derive(Serialize)]
        struct V2 {
            name: String,
            cert: Option<DeviceCert>,
        }
        let v1 = postcard::to_stdvec(&V1 { name: "a".into() }).unwrap();
        assert!(JoinRequest::decode(&v1).unwrap().token.is_none());
        let v2 = postcard::to_stdvec(&V2 {
            name: "b".into(),
            cert: None,
        })
        .unwrap();
        assert_eq!(JoinRequest::decode(&v2).unwrap().name, "b");
        let v3 = postcard::to_stdvec(&JoinRequest {
            name: "c".into(),
            cert: None,
            token: Some([7; 8]),
        })
        .unwrap();
        assert_eq!(JoinRequest::decode(&v3).unwrap().token, Some([7; 8]));
        // And an older version reading the newest form sees what it knows.
        assert_eq!(postcard::from_bytes::<JoinRequestV2>(&v3).unwrap().name, "c");
    }

    #[test]
    fn data_saver_tightens_the_limits() {
        let mut settings = Settings::default();
        let roomy = settings.policy();
        settings.data_saver = true;
        let tight = settings.policy();
        assert!(tight.auto_image_bytes < roomy.auto_image_bytes);
        assert!(tight.peers_want < roomy.peers_want && tight.doze && !roomy.doze);
        settings.ignored = vec!["zz".into(), "ab".repeat(32)];
        settings.volumes.insert("ab".repeat(32), 900);
        settings.tidy();
        assert_eq!(settings.ignored.len(), 1);
        assert_eq!(settings.volumes["ab".repeat(32).as_str()], 200);
    }
}
