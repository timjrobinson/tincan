//! What goes between devices: three protocols, each length-prefixed postcard frames on a
//! bidirectional stream. The messages are positional, and old versions are still out
//! there: a field may be added at the end of a message (older readers ignore the tail,
//! and `decode` reads the shorter form), a variant never.

mod join;
mod link;
mod peer;

use anyhow::{ensure, Result};
use iroh::endpoint::{RecvStream, SendStream};
use serde::{de::DeserializeOwned, Serialize};

pub use join::*;
pub use link::*;
pub use peer::*;

pub const ALPN_PEER: &[u8] = b"tincan/peer/1";
pub const ALPN_JOIN: &[u8] = b"tincan/join/1";
pub const ALPN_LINK: &[u8] = b"tincan/link/1";
pub const MAX_FRAME: usize = 1024 * 1024;

pub async fn write_frame<T: Serialize>(send: &mut SendStream, msg: &T) -> Result<()> {
    let bytes = postcard::to_stdvec(msg)?;
    write_frame_bytes(send, &bytes).await
}

pub async fn write_frame_bytes(send: &mut SendStream, bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() <= MAX_FRAME, "frame too large");
    send.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
    send.write_all(bytes).await?;
    Ok(())
}

/// One frame, its length checked before anything is set aside for it.
pub async fn read_frame_bytes(recv: &mut RecvStream) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    ensure!(len <= MAX_FRAME, "frame too large");
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(buf)
}

pub async fn read_frame<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    Ok(postcard::from_bytes(&read_frame_bytes(recv).await?)?)
}

#[cfg(test)]
mod noise {
    use rand::Rng;

    /// Whatever arrives from the network, a decoder answers and does not panic or run
    /// away. Random bytes, and real messages cut short or damaged.
    #[test]
    fn decoders_survive_anything() {
        let mut rng = rand::rng();
        for round in 0..20_000 {
            let len = rng.random_range(0..if round % 50 == 0 { 4096 } else { 96 });
            let mut bytes = vec![0u8; len];
            rng.fill(&mut bytes[..]);
            // Low numbers first makes more of them get past the variant tag.
            if let Some(first) = bytes.first_mut() {
                *first %= 12;
            }
            let _ = super::peer::PeerMsg::decode(&bytes);
            let _ = super::peer::VoiceNote::decode(&bytes);
            let _ = super::join::JoinRequest::decode(&bytes);
            let _ = super::link::LinkMsg::decode(&bytes);
            let _ = postcard::from_bytes::<crate::event::EventBody>(&bytes);
            let _ = crate::image::image_dimensions(&bytes);
            let _ = crate::image::image_mime(&bytes);
        }
        // Picture headers that are right at the start and nonsense after.
        for head in [&b"\x89PNG\r\n\x1a\n"[..], b"GIF89a", b"\xff\xd8\xff", b"RIFF\0\0\0\0WEBPVP8 ", b"RIFF\0\0\0\0WEBPVP8L", b"RIFF\0\0\0\0WEBPVP8X"] {
            for _ in 0..5_000 {
                let mut bytes = head.to_vec();
                let more = rng.random_range(0..64);
                bytes.extend((0..more).map(|_| rng.random::<u8>()));
                let _ = crate::image::image_dimensions(&bytes);
            }
        }
    }
}
