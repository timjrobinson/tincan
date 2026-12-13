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

/// The lowest H.264 level (`level_idc`) that allows pictures this size this often.
pub fn level_for(width: usize, height: usize, fps: u32) -> u8 {
    let blocks = width.div_ceil(16) * height.div_ceil(16);
    let rate = blocks * fps as usize;
    // Level, blocks a second, blocks a picture.
    const LEVELS: [(u8, usize, usize); 7] = [
        (31, 108_000, 3_600),
        (32, 216_000, 5_120),
        (40, 245_760, 8_192),
        (42, 522_240, 8_704),
        (50, 589_824, 22_080),
        (51, 983_040, 36_864),
        (52, 2_073_600, 36_864),
    ];
    LEVELS
        .iter()
        .find(|(_, per_second, per_picture)| rate <= *per_second && blocks <= *per_picture)
        .map_or(52, |level| level.0)
}

/// An encoder on a graphics card that takes pictures as planes.
#[allow(dead_code)]
pub trait Card {
    /// As `codec::Encoder::encode`.
    fn encode(&mut self, picture: &crate::convert::Planes, ts: u64, key: bool) -> anyhow::Result<Option<Encoded<'_>>>;
    /// As `codec::Encoder::set_overlapped`.
    fn set_overlapped(&mut self, overlapped: bool);
}
