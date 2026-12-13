//! The kinds of ID there are, and reading them from the hex the interface uses.
//!
//! Rooms, devices and people are all public keys. The aliases say which is meant; the
//! compiler does not tell them apart.

use anyhow::{anyhow, Context, Result};
use iroh::PublicKey;

/// A chatroom: the public half of its key, which is also its invite code.
pub type RoomId = PublicKey;
/// One installation of the app: its endpoint, and the author of what it writes.
pub type DeviceId = PublicKey;
/// A profile key. For someone's first device, that device's own key.
pub type PersonId = PublicKey;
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

pub fn parse_key(id: &str) -> Result<PublicKey> {
    id.parse().map_err(|_| anyhow!("bad id"))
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
        assert!(same_token(b"abc", b"abc") && !same_token(b"abc", b"abd") && !same_token(b"a", b"ab"));
    }
}
