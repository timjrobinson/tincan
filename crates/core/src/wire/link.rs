//! `tincan/link/1`: between the devices of one person.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::{
    event::{ChannelKind, DeviceCert, SignedEvent},
    ids::{Asker, DeviceId, InviteToken, PersonId, RoomId},
    store::SecretBytes,
};

/// Between two devices of one person, on `tincan/link/1`.
#[derive(Clone, Serialize, Deserialize)]
pub enum LinkMsg {
    /// A new device presenting the one-time code it was shown. Answered with `Grant` or
    /// `Refused`.
    Claim {
        token: [u8; 16],
    },
    /// The profile key, which makes the new device one of this person's.
    Grant {
        profile: SecretBytes,
    },
    Refused,
    /// First frame each way on a lasting connection. The person's first device is its own
    /// proof; the others show a certificate.
    Hello {
        cert: Option<DeviceCert>,
    },
    State(ProfileState),
    /// Something only a chatroom's owner can do, asked of another of their devices. Answered
    /// with `Done`. Version 0.3 drops the connection on these two, so they are only sent to
    /// a device whose `State` came in the current form.
    Do {
        id: u64,
        room: RoomId,
        cmd: OwnerCmd,
    },
    Done {
        id: u64,
        error: Option<String>,
    },
    /// The room-key events a device holds, sent when its count of them matches another's
    /// and its digest of them does not: somewhere the two differ.
    RoomLog {
        room: RoomId,
        events: Vec<SignedEvent>,
    },
}

/// Only what kind of message it is: several carry a code, a key or an invite token, and
/// none of those belongs in a log.
impl std::fmt::Debug for LinkMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            LinkMsg::Claim { .. } => "Claim",
            LinkMsg::Grant { .. } => "Grant",
            LinkMsg::Refused => "Refused",
            LinkMsg::Hello { .. } => "Hello",
            LinkMsg::State(_) => "State",
            LinkMsg::Do { .. } => "Do",
            LinkMsg::Done { .. } => "Done",
            LinkMsg::RoomLog { .. } => "RoomLog",
        })
    }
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
    devices: Vec<DeviceId>,
}

/// What a person's devices keep the same between them. Each part is last-writer-wins.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ProfileState {
    pub name: Option<(String, u64)>,
    /// Room, whether the person wants to be in it, and when that was decided.
    pub rooms: Vec<(RoomId, bool, u64)>,
    pub devices: Vec<DeviceId>,
    /// The keys of the person's own chatrooms, so that any of their devices can act as the
    /// owner. Each is checked against the room ID it comes with.
    pub keys: Vec<(RoomId, SecretBytes)>,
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

/// Without the invite tokens (`gates`) and the keys.
impl std::fmt::Debug for ProfileState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProfileState")
            .field("name", &self.name)
            .field("rooms", &self.rooms.len())
            .field("devices", &self.devices.len())
            .field("keys", &self.keys.len())
            .field("old", &self.old)
            .finish_non_exhaustive()
    }
}

/// People turned away from a chatroom, each with when.
pub type Declined = Vec<(Asker, u64)>;

/// A join request as the device that received it describes it to the person's others.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinAsk {
    pub requester: DeviceId,
    pub person: PersonId,
    pub name: String,
    pub ts: u64,
}

/// The owner's actions that any of the owner's devices can take.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OwnerCmd {
    Approve {
        requester: DeviceId,
    },
    Deny {
        requester: DeviceId,
    },
    /// `member` is a person: every device of theirs goes.
    Remove {
        member: PersonId,
        purge: bool,
    },
    Channel {
        kind: ChannelKind,
        name: String,
    },
    /// Two different room events were signed with the same number, by two of the owner's
    /// devices out of touch with each other. Members hold one or the other, so what both
    /// say is said again, after everything else, for everyone.
    Heal {
        a: SignedEvent,
        b: SignedEvent,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    #[test]
    fn link_state_reads_across_versions() {
        #[derive(Serialize)]
        enum Old {
            _Claim,
            _Grant,
            _Refused,
            _Hello,
            State(
                Option<(String, u64)>,
                Vec<(RoomId, bool, u64)>,
                Vec<DeviceId>,
            ),
        }
        let room = SecretKey::generate();
        let id = RoomId::from_key(room.public());
        let rooms = vec![(id, true, 7)];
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
            keys: vec![(id, SecretBytes(room.to_bytes()))],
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
}
