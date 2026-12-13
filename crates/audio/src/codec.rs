//! Opus, both ways. Mono, 48 kHz, 20 ms frames at 32 kbit/s. The encoder puts a coarse copy
//! of each frame into the packet after it (in-band FEC) and sends nothing during silence
//! (DTX); the decoder uses that copy when exactly the packet before went missing.

use anyhow::{anyhow, Result};

use crate::{peak, FRAME, RATE};

pub(crate) fn opus_err(err: opus::Error) -> anyhow::Error {
    anyhow!("opus: {err}")
}

/// How much loss the encoder is told to expect, in percent. It decides how much of each
/// packet is spent on the copy of the frame before; at zero there is no copy at all, and
/// the recovery test below fails.
const EXPECTED_LOSS: i32 = 5;

/// Turns a stream of microphone samples into Opus packets.
pub struct Encoder {
    opus: opus::Encoder,
    pending: Vec<f32>,
    out: Vec<u8>,
}

impl Encoder {
    pub fn new() -> Result<Self> {
        let mut opus = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip)
            .map_err(opus_err)?;
        opus.set_bitrate(opus::Bitrate::Bits(32_000))
            .map_err(opus_err)?;
        opus.set_inband_fec(true).map_err(opus_err)?;
        opus.set_packet_loss_perc(EXPECTED_LOSS).map_err(opus_err)?;
        // Send next to nothing during silence.
        opus.set_dtx(true).map_err(opus_err)?;
        Ok(Self {
            opus,
            pending: Vec::with_capacity(FRAME * 2),
            out: vec![0; 1275],
        })
    }

    /// Feeds mono 48 kHz samples. `emit` gets each finished packet along with the peak level
    /// of the audio in it; packets that only say "still silent" are not emitted.
    pub fn push(&mut self, samples: &[f32], mut emit: impl FnMut(&[u8], f32)) -> Result<()> {
        self.pending.extend_from_slice(samples);
        let mut start = 0;
        let mut result = Ok(());
        while self.pending.len() - start >= FRAME {
            let frame = &self.pending[start..start + FRAME];
            start += FRAME;
            match self.opus.encode_float(frame, &mut self.out) {
                Ok(n) if n > 2 => emit(&self.out[..n], peak(frame)),
                Ok(_) => {}
                Err(err) => {
                    result = Err(opus_err(err));
                    break;
                }
            }
        }
        self.pending.drain(..start);
        result
    }

    /// Forgets the samples waiting for a full frame and what came before them, so that
    /// nothing recorded earlier ends up in a later packet.
    pub fn reset(&mut self) {
        self.pending.clear();
        let _ = self.opus.reset_state();
    }
}

/// One speaker's decoder. Every call writes whole frames to the front of `out` and says how
/// many samples.
pub(crate) struct Decoder {
    opus: opus::Decoder,
}

impl Decoder {
    pub fn new() -> Result<Self> {
        let opus = opus::Decoder::new(RATE, opus::Channels::Mono).map_err(opus_err)?;
        Ok(Self { opus })
    }

    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize> {
        self.opus.decode_float(packet, out, false).map_err(opus_err)
    }

    /// One frame that never arrived, with nothing to go on: the decoder's best guess.
    pub fn conceal(&mut self, out: &mut [f32]) -> Result<usize> {
        self.opus
            .decode_float(&[], &mut out[..FRAME], false)
            .map_err(opus_err)
    }

    /// The frame before `next`, rebuilt from the copy `next` carries. Where it carries none
    /// this is the same guess as `conceal`. `next` still has to be decoded afterwards.
    pub fn recover(&mut self, next: &[u8], out: &mut [f32]) -> Result<usize> {
        self.opus
            .decode_float(next, &mut out[..FRAME], true)
            .map_err(opus_err)
    }

    pub fn reset(&mut self) {
        let _ = self.opus.reset_state();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_is_not_sent() {
        let mut enc = Encoder::new().unwrap();
        let mut sent = 0;
        for _ in 0..200 {
            enc.push(&[0.0; FRAME], |_, _| sent += 1).unwrap();
        }
        assert!(sent < 40, "{sent} packets for four seconds of silence");
    }

    #[test]
    fn reset_drops_what_was_waiting() {
        let mut enc = Encoder::new().unwrap();
        let mut sent = 0;
        enc.push(&crate::tone(FRAME - 1, 0), |_, _| sent += 1)
            .unwrap();
        enc.reset();
        enc.push(&crate::tone(FRAME - 1, 0), |_, _| sent += 1)
            .unwrap();
        assert_eq!(sent, 0, "a frame was made of samples from before the reset");
        enc.push(&crate::tone(1, 0), |_, _| sent += 1).unwrap();
        assert_eq!(sent, 1);
    }

    /// A voice-like sound that changes all the time, so that a guess from the frames before
    /// cannot be right: a swept buzz with a wandering loudness.
    fn speech(samples: usize) -> Vec<f32> {
        let mut phase = 0.0f32;
        (0..samples)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let pitch = 120.0 + 60.0 * (t * 9.0).sin();
                phase += pitch * std::f32::consts::TAU / RATE as f32;
                let buzz: f32 = (1..12).map(|h| (phase * h as f32).sin() / h as f32).sum();
                buzz * 0.25 * (0.6 + 0.4 * (t * 23.0).sin())
            })
            .collect()
    }

    fn difference(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f32>()
    }

    /// The copy of a lost frame carried by the packet after it is really used, and is
    /// closer to what was said than the decoder's guess.
    #[test]
    fn a_lost_frame_is_recovered_from_the_next_packet() {
        let mut enc = Encoder::new().unwrap();
        let mut packets = Vec::new();
        enc.push(&speech(FRAME * 60), |p, _| packets.push(p.to_vec()))
            .unwrap();
        assert_eq!(packets.len(), 60);

        let decode = |lost: Option<usize>, fec: bool| -> Vec<f32> {
            let mut dec = Decoder::new().unwrap();
            let mut pcm = vec![0.0; FRAME * 6];
            let mut out = Vec::new();
            for (i, p) in packets.iter().enumerate() {
                if Some(i) == lost {
                    continue;
                }
                if lost.is_some_and(|l| l + 1 == i) {
                    let n = if fec {
                        dec.recover(p, &mut pcm).unwrap()
                    } else {
                        dec.conceal(&mut pcm).unwrap()
                    };
                    assert_eq!(n, FRAME);
                    out.extend(&pcm[..n]);
                }
                let n = dec.decode(p, &mut pcm).unwrap();
                out.extend(&pcm[..n]);
            }
            out
        };
        let whole = decode(None, false);
        let mut better = 0;
        let lost_frames = [12, 20, 27, 33, 41, 48, 55];
        for lost in lost_frames {
            let at = lost * FRAME..(lost + 1) * FRAME;
            let guessed = difference(&decode(Some(lost), false)[at.clone()], &whole[at.clone()]);
            let recovered = difference(&decode(Some(lost), true)[at.clone()], &whole[at]);
            if recovered < guessed * 0.8 {
                better += 1;
            }
        }
        assert!(
            better >= lost_frames.len() - 1,
            "recovery beat guessing for only {better} of {} lost frames",
            lost_frames.len()
        );
    }
}
