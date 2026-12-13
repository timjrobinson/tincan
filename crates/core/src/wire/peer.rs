//! `tincan/peer/1`: member to member, one connection per room and peer.

use anyhow::{bail, Result};
use iroh::{SecretKey, Signature};
use serde::{Deserialize, Serialize};

use crate::{
    event::SignedEvent,
    ids::{Author, BlobHash, ChannelId, DeviceId, RoomId},
};

/// Member to member, on one stream of a connection scoped to a single room.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PeerMsg {
    /// First frame in each direction: which room, and proof that the sender belongs to it.
    Hello {
        room: RoomId,
        admit: SignedEvent,
    },
    /// For each author, the next sequence number the sender is missing.
    Have {
        heads: Vec<(Author, u64)>,
    },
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
    Hello {
        room: RoomId,
        admit: SignedEvent,
    },
    Have {
        heads: Vec<(Author, u64)>,
    },
    Events(Vec<SignedEvent>),
    Voice {
        channel: Option<ChannelId>,
        muted: bool,
    },
}

/// The one frame that asks to watch what a member is showing of their screen, on a stream
/// of its own on a member connection like a `BlobRequest` (which is 32 bytes, so the two
/// cannot be mistaken). The answer is a `WatchReply` frame and then, if it was `Ok`, video
/// until either side closes: `[len: u32 le][flags: u8][ts: u64 le, microseconds][len bytes]`
/// for each encoded frame, flag 1 marking one that can be decoded without those before it.
pub const WATCH_REQUEST: &[u8] = b"tincan/watch/1";
pub const VIDEO_KEY: u8 = 1;
/// More than any encoded frame should be: a key frame of a 4K screen is under a megabyte.
/// Larger ones are not sent, and a stream that carries one is dropped.
pub const MAX_VIDEO_FRAME: usize = 2 * 1024 * 1024;
/// What goes before each encoded frame on a watch stream.
pub const VIDEO_HEAD: usize = 13;

/// `[len: u32 le][flags: u8][ts: u64 le]` for a frame of `len` bytes.
pub fn video_head(len: usize, key: bool, ts: u64) -> [u8; VIDEO_HEAD] {
    let mut head = [0u8; VIDEO_HEAD];
    head[..4].copy_from_slice(&(len as u32).to_le_bytes());
    head[4] = if key { VIDEO_KEY } else { 0 };
    head[5..].copy_from_slice(&ts.to_le_bytes());
    head
}

/// The length, whether it is a key frame, and the timestamp.
pub fn read_video_head(head: &[u8; VIDEO_HEAD]) -> (usize, bool, u64) {
    (
        u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize,
        head[4] & VIDEO_KEY != 0,
        u64::from_le_bytes(head[5..].try_into().expect("8 bytes")),
    )
}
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

/// Voice datagram: `[VOICE_TAG][seq: u32 le][opus frame]`.
pub const VOICE_TAG: u8 = 1;
/// Presence datagram: `[PRESENCE_TAG][postcard VoiceNote]`. Passed from member to member in a
/// room too large for everyone to be connected to everyone. Version 0.2 ignores it.
pub const PRESENCE_TAG: u8 = 2;

const VOICE_DOMAIN: &[u8] = b"tincan-voice-v1";
/// A presence note is about 120 bytes.
pub const MAX_PRESENCE: usize = 256;

/// A device saying which voice channel it is in, signed so that it can be passed on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceNote {
    pub device: DeviceId,
    pub channel: Option<ChannelId>,
    pub muted: bool,
    /// The device's clock, in milliseconds. Only compared with its own earlier notes.
    pub stamp: u64,
    pub sig: Signature,
}

impl VoiceNote {
    fn bytes(
        room: &RoomId,
        device: &DeviceId,
        channel: Option<ChannelId>,
        muted: bool,
        stamp: u64,
    ) -> Vec<u8> {
        let mut buf = [VOICE_DOMAIN, room.as_bytes(), device.as_bytes()].concat();
        buf.push(channel.is_some() as u8);
        buf.extend_from_slice(&channel.unwrap_or(0).to_le_bytes());
        buf.push(muted as u8);
        buf.extend_from_slice(&stamp.to_le_bytes());
        buf
    }

    pub fn create(
        room: &RoomId,
        key: &SecretKey,
        channel: Option<ChannelId>,
        muted: bool,
        stamp: u64,
    ) -> Self {
        let device = DeviceId::from_key(key.public());
        Self {
            device,
            channel,
            muted,
            stamp,
            sig: key.sign(&Self::bytes(room, &device, channel, muted, stamp)),
        }
    }

    /// Reads a note from a presence datagram's body. Nothing may follow it: what did
    /// would be passed on to the whole room with it.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_PRESENCE {
            return None;
        }
        match postcard::take_from_bytes::<VoiceNote>(bytes) {
            Ok((note, [])) => Some(note),
            _ => None,
        }
    }

    pub fn verify(&self, room: &RoomId) -> Result<()> {
        self.device
            .key()
            .verify(
                &Self::bytes(room, &self.device, self.channel, self.muted, self.stamp),
                &self.sig,
            )
            .map_err(|_| anyhow::anyhow!("bad voice note signature"))
    }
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
            Voice {
                channel: Option<ChannelId>,
                muted: bool,
            },
        }
        // What 0.4 sends stops after `muted`.
        let old = postcard::to_stdvec(&Old::Voice {
            channel: Some(3),
            muted: true,
        })
        .unwrap();
        let PeerMsg::Voice {
            channel,
            muted,
            stream,
        } = PeerMsg::decode(&old).unwrap()
        else {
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
        assert_eq!(read_video_head(&video_head(77, true, 9)), (77, true, 9));
        assert_eq!(
            read_video_head(&video_head(0, false, u64::MAX)),
            (0, false, u64::MAX)
        );
    }
}
