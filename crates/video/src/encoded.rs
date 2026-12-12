//! What every encoder here has in common: what comes out, and how many bits it may use.

// Without `codec` nothing uses this: it is then only being type-checked.
#![cfg_attr(not(feature = "codec"), allow(dead_code))]

/// One encoded picture.
pub struct Encoded<'a> {
    /// Whether it can be decoded without those before it.
    pub key: bool,
    /// The time its picture was given to the encoder with.
    pub ts: u64,
    /// Annex B.
    pub data: &'a [u8],
}

/// Bits per second for a picture this size this often: about 6 Mbit/s for 1080p at 60, 9 for
/// 1440p, 4 for 1080p at 30. Everyone watching is sent this much.
pub fn bitrate_for(width: usize, height: usize, fps: u32) -> u32 {
    let size = (width * height) as f64 / (1920.0 * 1080.0);
    let rate = if fps > 30 { 1.0 } else { 0.65 };
    ((6_000_000.0 * size.powf(0.75) * rate) as u32).clamp(500_000, 20_000_000)
}
