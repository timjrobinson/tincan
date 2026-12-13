//! The kinds of ID there are, and reading them from the hex the interface uses.
//!
//! Rooms, devices and people are all public keys, and the same key can be two of them:
//! someone's first device has the person's own key, and a room's key is also the author
//! of the room's own events. Each kind is a type of its own, so that one is not passed
//! where another is meant, and every crossing from one to another is a function in this
//! file with a name that says why it is right. On the wire, on disk and as text they are
//! all just the key.

use anyhow::{anyhow, Context, Result};
use iroh::PublicKey;
use serde::{Deserialize, Serialize};

/// The start of an ID, as hex.
#[derive(Clone, Copy)]
pub struct Short([u8; 5]);

impl std::fmt::Display for Short {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

macro_rules! key_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(PublicKey);

        impl $name {
            /// From a key that is known to be of this kind: one iroh gave us for the other
            /// end of a connection, the public half of a secret key, bytes from a column
            /// that holds this kind. Not from another kind of ID's `key()`: the crossings
            /// between kinds have names of their own.
            pub fn from_key(key: PublicKey) -> Self {
                Self(key)
            }

            /// The key itself, for iroh: to dial it, or to check a signature made with it.
            pub fn key(&self) -> PublicKey {
                self.0
            }

            pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self> {
                Ok(Self(PublicKey::from_bytes(bytes).map_err(|_| anyhow!("bad id"))?))
            }

            pub fn as_bytes(&self) -> &[u8; 32] {
                self.0.as_bytes()
            }

            /// The first few characters, for logs.
            pub fn fmt_short(&self) -> Short {
                let bytes = self.0.as_bytes();
                Short([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4]])
            }
        }

        /// Hex, as the interface and the names of settings have it.
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Display::fmt(&self.0, f)
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Debug::fmt(&self.0, f)
            }
        }

        impl std::str::FromStr for $name {
            type Err = anyhow::Error;

            fn from_str(s: &str) -> Result<Self> {
                Ok(Self(s.parse().map_err(|_| anyhow!("bad id"))?))
            }
        }
    };
}

key_id! {
    /// A chatroom: the public half of its key, which is also its invite code.
    RoomId
}
key_id! {
    /// One installation of the app: its endpoint, and the author of what it writes.
    /// Membership, sequence numbers, removal and connections go by device.
    DeviceId
}
key_id! {
    /// A profile key. For someone's first device, that device's own key. Names, ignoring,
    /// volumes and what the interface shows go by person.
    PersonId
}
key_id! {
    /// Who signed an event and numbers it: a device, or the room itself for the events
    /// only its owner can write. The logs, and what peers tell each other they hold, go
    /// by author.
    Author
}
key_id! {
    /// Someone the owner said no to. Both the device that asked and the person it said it
    /// belonged to are put on the list, which does not say which is which.
    Asker
}

impl RoomId {
    /// The room as the author of its own events.
    pub fn as_author(&self) -> Author {
        Author(self.0)
    }
}

impl DeviceId {
    /// The device as the author of what it writes.
    pub fn as_author(&self) -> Author {
        Author(self.0)
    }

    /// For looking the device up among those turned away.
    pub fn as_asker(&self) -> Asker {
        Asker(self.0)
    }
}

impl PersonId {
    /// The person a device is when nothing says it is anybody else's: it shows no
    /// certificate, was admitted with a plain `Admit`, or has not proved its claim (a
    /// device then speaks only for itself). For whose device it is by its admission or
    /// its proof, ask the room's state (`claimed_of`, `person_of`), not this.
    pub fn of_first_device(device: DeviceId) -> Self {
        Self(device.0)
    }

    /// Whether the device has this person's own key, which makes it theirs without a
    /// certificate.
    pub fn is_device(&self, device: &DeviceId) -> bool {
        self.0 == device.0
    }

    /// For looking the person up among those turned away.
    pub fn as_asker(&self) -> Asker {
        Asker(self.0)
    }
}

impl Author {
    /// Whether this is the room writing, not one of its members.
    pub fn is_room(&self, room: &RoomId) -> bool {
        self.0 == room.0
    }

    /// The device that wrote it, unless it was the room.
    pub fn device_in(&self, room: &RoomId) -> Option<DeviceId> {
        (!self.is_room(room)).then_some(DeviceId(self.0))
    }

    /// The author taken as a device, where the room is not at hand to tell them apart.
    /// Right for an event of a kind only members write, and for looking the author up
    /// among the members (the room is not one, so its own events find nobody).
    pub fn as_device(&self) -> DeviceId {
        DeviceId(self.0)
    }
}

pub type ChannelId = u32;
/// The part of an invite code after the room ID, which the owner can replace.
pub type InviteToken = [u8; 8];
/// Images are named by the BLAKE3 hash of their bytes.
pub type BlobHash = [u8; 32];

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim();
    // Checked first: `from_str_radix` would also take a sign.
    if s.len() != N * 2 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

pub fn parse_room(id: &str) -> Result<RoomId> {
    id.parse().map_err(|_| anyhow!("bad room id"))
}

pub fn parse_device(id: &str) -> Result<DeviceId> {
    id.parse()
}

pub fn parse_person(id: &str) -> Result<PersonId> {
    id.parse()
}

pub fn parse_hash(id: &str) -> Result<BlobHash> {
    from_hex(id).context("bad image id")
}

/// Whether two secret tokens are the same, in time that does not depend on where they differ.
pub fn same_token(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_only_hex() {
        assert_eq!(from_hex::<2>("0aFf"), Some([0x0a, 0xff]));
        assert_eq!(from_hex::<2>(" 0aff "), Some([0x0a, 0xff]));
        assert_eq!(from_hex::<1>("+f"), None);
        assert_eq!(from_hex::<1>("f"), None);
        assert_eq!(from_hex::<1>("é"), None);
        assert_eq!(to_hex(&[0x0a, 0xff]), "0aff");
        assert!(
            same_token(b"abc", b"abc") && !same_token(b"abc", b"abd") && !same_token(b"a", b"ab")
        );
    }
}
