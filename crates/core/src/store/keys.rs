//! The names used in the key-value table. Each is written here and nowhere else.

use crate::ids::RoomId;

/// This device's secret key (sealed, if there is a password).
pub const SECRET: &str = "secret";
/// The profile key a linked device was handed (sealed likewise).
pub const PROFILE: &str = "profile";
pub const NAME: &str = "name";
pub const NAME_TS: &str = "name_ts";
pub const SETTINGS: &str = "settings";
/// What is kept of the password (`vault::VaultRow`).
pub const VAULT: &str = "vault";
/// Set once the images kept from before they were checked on arrival have been checked.
pub const BLOBS_VETTED: &str = "blobs_vetted";

/// Prefixes of the per-room entries. `Store::delete_room` removes every one of them, so a
/// new kind of entry belongs in this list.
pub const PER_ROOM: [&str; 7] = [
    "invite",
    "closed",
    "roomkey",
    "declined_cleared",
    "heal",
    "fresh",
    "proj",
];

/// The replaceable part of the room's invite code.
pub fn invite(room: &RoomId) -> String {
    format!("invite:{room}")
}

/// Present while the room is not taking join requests.
pub fn closed(room: &RoomId) -> String {
    format!("closed:{room}")
}

/// The room's key, on a device of the owner other than the one the room was made on.
/// Sealed like the other secret keys: `vault.rs` finds these by their prefix.
pub fn room_key(room: &RoomId) -> String {
    format!("{ROOM_KEY_PREFIX}{room}")
}
pub const ROOM_KEY_PREFIX: &str = "roomkey:";

/// When the list of people turned away was last emptied.
pub fn declined_cleared(room: &RoomId) -> String {
    format!("declined_cleared:{room}")
}

/// Pairs of conflicting room events still to be said again.
pub fn heal(room: &RoomId) -> String {
    format!("heal:{room}")
}

/// Present from joining a room until a member has told us what they hold of it: until
/// then this device does not write, since it may have written here before.
pub fn fresh(room: &RoomId) -> String {
    format!("fresh:{room}")
}

/// Which version of the message index was last built for the room.
pub fn projection(room: &RoomId) -> String {
    format!("proj:{room}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_room_entry_is_deleted_with_its_room() {
        let room = RoomId::from_key(iroh::SecretKey::generate().public());
        for key in [
            invite(&room),
            closed(&room),
            room_key(&room),
            declined_cleared(&room),
            heal(&room),
            fresh(&room),
            projection(&room),
        ] {
            let prefix = key.split(':').next().unwrap();
            assert!(PER_ROOM.contains(&prefix), "{prefix} is not in PER_ROOM");
        }
    }
}
