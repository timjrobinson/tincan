//! What is in a room's log: events, how they are signed and checked, and the certificate
//! that ties a device to a person. `EventBody` is positional: only ever append variants.

use anyhow::{bail, ensure, Result};
use iroh::{SecretKey, Signature};
use serde::{Deserialize, Serialize};

use crate::ids::{Author, BlobHash, ChannelId, DeviceId, PersonId, RoomId};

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

const SIGN_DOMAIN: &[u8] = b"tincan-event-v1";
const DEVICE_DOMAIN: &[u8] = b"tincan-device-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum ChannelKind {
    Text,
    Voice,
}

/// What an event says. New variants must only ever be appended: the encoding is positional.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EventBody {
    /// Room key only. Names the room and its owner: the device the room was made on.
    RoomMeta { name: String, owner: DeviceId },
    /// Room key only. Creates a channel, or renames it if the id exists.
    Channel {
        id: ChannelId,
        kind: ChannelKind,
        name: String,
    },
    /// Room key only. This signed event is the member's proof of membership. The device
    /// is taken to be its own person (`PersonId::of_first_device`).
    Admit { member: DeviceId, name: String },
    /// Room key only. Revokes a membership. `upto` is the first sequence number of the
    /// member's own events that no longer counts.
    Remove { member: DeviceId, upto: u64 },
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
        device: DeviceId,
        person: PersonId,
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
    pub author: Author,
    pub seq: u64,
    pub payload: Vec<u8>,
    pub sig: Signature,
}

fn signing_bytes(room: &RoomId, author: &Author, seq: u64, payload: &[u8]) -> Vec<u8> {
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
        let author = Author::from_key(key.public());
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
            .key()
            .verify(
                &signing_bytes(room, &self.author, self.seq, &self.payload),
                &self.sig,
            )
            .map_err(|_| anyhow::anyhow!("bad event signature"))?;
        // Properly signed, so it is the author's event; but if this version cannot read
        // it, it was written by a newer one (`Unreadable`).
        let event: Event = postcard::from_bytes(&self.payload).map_err(|_| Unreadable)?;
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
    pub fn verify_admit(&self, room: &RoomId, member: &DeviceId) -> Result<()> {
        ensure!(
            self.author.is_room(room),
            "admission not signed by the room"
        );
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

/// An event that is validly signed and that this version cannot decode: a kind of event
/// added since. Its author's log cannot be followed past it until the app is updated.
#[derive(Debug)]
pub struct Unreadable;

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an event from a newer version of Tincan")
    }
}

impl std::error::Error for Unreadable {}

/// A person's statement that `device` is one of theirs, signed with their profile key. All of
/// a person's devices hold that key, so any of them can link another.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceCert {
    pub person: PersonId,
    pub device: DeviceId,
    pub sig: Signature,
}

fn device_bytes(person: &PersonId, device: &DeviceId) -> Vec<u8> {
    [DEVICE_DOMAIN, person.as_bytes(), device.as_bytes()].concat()
}

impl DeviceCert {
    pub fn create(profile: &SecretKey, device: DeviceId) -> Self {
        let person = PersonId::from_key(profile.public());
        Self {
            person,
            device,
            sig: profile.sign(&device_bytes(&person, &device)),
        }
    }

    /// Checks that `device`, the key the other end of a connection proved it holds, belongs
    /// to the person named.
    pub fn verify(&self, device: &DeviceId) -> Result<()> {
        ensure!(self.device == *device, "certificate is for another device");
        self.person
            .key()
            .verify(&device_bytes(&self.person, &self.device), &self.sig)
            .map_err(|_| anyhow::anyhow!("bad device certificate"))
    }
}

/// Whether a name may appear in an event. This is what every version checks on receipt,
/// so it can never be made stricter: an event that was fine yesterday must stay fine.
/// What a person types goes through [`clean_name`] first.
pub fn check_name(name: &str) -> Result<()> {
    let n = name.trim().chars().count();
    ensure!(
        n >= 1 && name.chars().count() <= MAX_NAME_LEN,
        "name must be 1-{MAX_NAME_LEN} characters"
    );
    ensure!(
        !name.chars().any(|c| c.is_control()),
        "name contains control characters"
    );
    Ok(())
}

/// Characters that change how the text around them is laid out or that cannot be seen:
/// direction overrides and isolates, zero-width characters, the byte-order mark.
pub fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{061c}'
    )
}

/// A name as typed, made fit to be one: trimmed, without invisible characters.
pub fn clean_name(name: &str) -> Result<String> {
    let name: String = name.trim().chars().filter(|c| !is_invisible(*c)).collect();
    check_name(&name)?;
    Ok(name)
}

/// A name someone else chose, as it is kept and shown. `check_name` cannot turn a name
/// away for what is in it (the event carrying it is validly signed and has to be taken),
/// so what cannot be seen, and what turns the text around it, is left out here, the same
/// for everyone.
pub fn shown_name(name: &str) -> String {
    let shown = clean_label(name, MAX_NAME_LEN);
    if shown.is_empty() {
        "Unnamed".into()
    } else {
        shown
    }
}

/// Text from a peer that is shown on one line (a stream's title), made safe to show.
pub fn clean_label(text: &str, max: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !is_invisible(*c))
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_others_are_shown_without_tricks() {
        assert_eq!(shown_name("\u{202e}ecilA\u{200b}"), "ecilA");
        assert_eq!(shown_name("\u{200b}\u{202e}"), "Unnamed");
        assert_eq!(shown_name("Zoë 🙂"), "Zoë 🙂");
    }

    #[test]
    fn typed_names_lose_what_cannot_be_seen() {
        assert_eq!(clean_name("  Al\u{202e}ice\u{200b} ").unwrap(), "Alice");
        assert!(clean_name("\u{200b}").is_err());
        assert!(check_name("a\nb").is_err());
        assert_eq!(clean_label("A\u{202e} game\n", 80), "A game");
    }

    #[test]
    fn an_event_of_a_kind_added_later_is_told_apart() {
        let room = SecretKey::generate();
        let id = RoomId::from_key(room.public());
        // A variant number this version does not know, signed properly.
        let mut payload = postcard::to_stdvec(&1u64).unwrap();
        payload.push(200);
        let author = id.as_author();
        let sig = room.sign(&signing_bytes(&id, &author, 0, &payload));
        let ev = SignedEvent {
            author,
            seq: 0,
            payload,
            sig,
        };
        assert!(ev.verify(&id).unwrap_err().is::<Unreadable>());
        // Tampered with, it is just a bad signature.
        let mut bad = ev.clone();
        bad.payload.push(1);
        assert!(!bad.verify(&id).unwrap_err().is::<Unreadable>());
    }
}
