//! Everything handed to the interface, as JSON. IDs are hex strings. Nothing in here is
//! stored or sent to a peer.

use serde::Serialize;

use crate::{
    event::ChannelKind,
    ids::{to_hex, ChannelId},
    image::thumb_url,
    settings::Settings,
    state::{Message, MessageKind, Status},
    store::BlobRef,
};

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
    /// When the newest message stored for the channel was shown. 0: there is none.
    pub latest_ts: u64,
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
    pub status: Status,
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
    pub kind: MessageKind,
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

impl MessageView {
    /// A message as the interface takes it. `blob` is how things stand with its picture.
    pub fn new(msg: &Message, blob: Option<BlobRef>) -> Self {
        Self {
            id: msg.id(),
            channel: msg.channel,
            author: msg.person.to_string(),
            ts: msg.ts,
            kind: msg.kind,
            text: msg.text.clone(),
            image: msg.image.as_ref().map(|image| ImageView {
                hash: to_hex(&image.hash),
                width: image.width,
                height: image.height,
                size: image.size,
                available: blob.is_some_and(|b| b.have),
                held: blob.is_some_and(|b| b.held),
                thumb: thumb_url(&image.thumb),
            }),
        }
    }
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
    Profile {
        me: ProfileView,
    },
    Room {
        room: RoomView,
    },
    RoomRemoved {
        room_id: String,
    },
    Message {
        room_id: String,
        message: MessageView,
    },
    /// An image that was missing has arrived.
    Image {
        room_id: String,
        hash: String,
    },
    MyVoice {
        voice: Option<MyVoiceView>,
    },
    Settings {
        settings: Settings,
    },
    /// A new device has taken the link code this device was offering.
    LinkDone {
        code: String,
    },
    /// The node has shut down: there will be no more events.
    Closed,
    /// What the interface has loaded may be out of date: fetch it again.
    Resync,
}
