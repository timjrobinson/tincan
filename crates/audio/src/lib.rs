//! Voice for Tincan. Everything on the wire and in the mixer is mono, 48 kHz, in 20 ms Opus
//! frames; the device layer converts to and from whatever the sound card wants.
//!
//! | File | Owns |
//! | --- | --- |
//! | `codec.rs` | Opus: [`Encoder`] (samples to packets) and the per-speaker `Decoder`, with loss recovery. |
//! | `mixer.rs` | [`Mixer`]: one jitter buffer per speaker, restart detection, who is heard, the limiter. |
//! | `resample.rs` | [`Resampler`]: sample rate conversion, with a low-pass when going down. |
//! | `ring.rs` | The lock-free queue of samples between a sound card's callback and a worker thread. |
//! | `downmix.rs` | Making one channel out of a microphone's several. |
//! | `session.rs` | [`Session`]: when the devices run, what is dropped on mute, switch and leave, who is speaking. No sound card needed: it drives a [`Backend`]. |
//! | `supervise.rs` | Keeping one device open: retrying, and reopening after it was unplugged. |
//! | `device.rs` | cpal: [`Engine`], the real microphone and speakers (feature `device`). |
//!
//! Nothing here knows about the network: a shell hands packets in and gets packets out.

mod codec;
// Only the device layer uses it; it is always built so that its tests always run.
#[cfg_attr(not(feature = "device"), allow(dead_code))]
mod downmix;
mod mixer;
mod resample;
// Only the device layer uses it; it is always built so that its tests always run.
#[cfg_attr(not(feature = "device"), allow(dead_code))]
mod ring;
mod session;
// Only the device layer uses it; it is always built so that its tests always run.
#[cfg_attr(not(feature = "device"), allow(dead_code))]
mod supervise;

#[cfg(feature = "device")]
mod device;
#[cfg(feature = "device")]
pub use device::{devices, DeviceInfo, DeviceList, Devices, Engine};

pub use codec::Encoder;
pub use mixer::Mixer;
pub use resample::Resampler;
pub use session::{spawn, Backend, Choice, Event, Handle, Inbox, Session, Sound, Voice};

pub const RATE: u32 = 48_000;
/// Samples in one 20 ms frame.
pub const FRAME: usize = 960;

/// A frame this loud or louder counts as someone talking.
pub(crate) const SPEAKING_LEVEL: f32 = 0.02;
pub(crate) const SPEAKING_HOLD: std::time::Duration = std::time::Duration::from_millis(300);

pub fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |m, s| m.max(s.abs()))
}

#[cfg(test)]
pub(crate) fn tone(samples: usize, offset: usize) -> Vec<f32> {
    (0..samples)
        .map(|i| ((i + offset) as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.5)
        .collect()
}
