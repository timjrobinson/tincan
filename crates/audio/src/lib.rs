//! Voice for Tincan. Everything on the wire and in the mixer is mono, 48 kHz, in 20 ms Opus
//! frames; the device layer converts to and from whatever the sound card wants.

use std::{
    collections::{hash_map::Entry, HashMap, VecDeque},
    hash::Hash,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Result};

#[cfg(feature = "device")]
mod device;
#[cfg(feature = "device")]
pub use device::{devices, Choice, DeviceInfo, DeviceList, Engine};

pub const RATE: u32 = 48_000;
/// Samples in one 20 ms frame.
pub const FRAME: usize = 960;

/// A frame this loud or louder counts as someone talking.
const SPEAKING_LEVEL: f32 = 0.02;
const SPEAKING_HOLD: Duration = Duration::from_millis(300);
/// Start playing a stream once this much is buffered, to ride out uneven arrival.
const PRIME: usize = FRAME * 3;
/// Never sit further behind real time than this.
const MAX_BUFFER: usize = FRAME * 12;
const TRIM_TO: usize = FRAME * 4;
/// How many people are mixed at once. Past this it is noise anyway, and the cost of a crowd
/// all sending at once stays bounded.
const MAX_MIXED: usize = 8;

fn opus_err(err: opus::Error) -> anyhow::Error {
    anyhow!("opus: {err}")
}

pub fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |m, s| m.max(s.abs()))
}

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
        opus.set_bitrate(opus::Bitrate::Bits(32_000)).map_err(opus_err)?;
        opus.set_inband_fec(true).map_err(opus_err)?;
        opus.set_packet_loss_perc(5).map_err(opus_err)?;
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
        while self.pending.len() - start >= FRAME {
            let frame = &self.pending[start..start + FRAME];
            let n = self.opus.encode_float(frame, &mut self.out).map_err(opus_err)?;
            if n > 2 {
                emit(&self.out[..n], peak(frame));
            }
            start += FRAME;
        }
        self.pending.drain(..start);
        Ok(())
    }
}

struct Stream {
    opus: opus::Decoder,
    buf: VecDeque<f32>,
    primed: bool,
    last_seq: Option<u32>,
    last_loud: Option<Instant>,
    last_packet: Instant,
    /// How loud the listener wants this speaker: 1.0 is as sent.
    gain: f32,
}

/// Decodes what each peer sends and mixes it into one signal for the speakers.
pub struct Mixer<K> {
    streams: HashMap<K, Stream>,
    pcm: Vec<f32>,
}

impl<K: Eq + Hash + Copy> Default for Mixer<K> {
    fn default() -> Self {
        Self {
            streams: HashMap::new(),
            pcm: vec![0.0; FRAME * 6],
        }
    }
}

impl<K: Eq + Hash + Copy> Mixer<K> {
    pub fn clear(&mut self) {
        self.streams.clear();
    }

    /// Sets how loud a peer is played from now on. They need to have sent something first.
    pub fn set_gain(&mut self, peer: K, gain: f32) {
        if let Some(stream) = self.streams.get_mut(&peer) {
            stream.gain = gain.clamp(0.0, 4.0);
        }
    }

    /// Takes one packet from a peer. `seq` goes up by one for each packet they send.
    pub fn push(&mut self, peer: K, seq: u32, packet: &[u8]) -> Result<()> {
        let now = Instant::now();
        let stream = match self.streams.entry(peer) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let opus = opus::Decoder::new(RATE, opus::Channels::Mono).map_err(opus_err)?;
                entry.insert(Stream {
                    opus,
                    buf: VecDeque::new(),
                    primed: false,
                    last_seq: None,
                    last_loud: None,
                    last_packet: now,
                    gain: 1.0,
                })
            }
        };
        if let Some(last) = stream.last_seq {
            let ahead = seq.wrapping_sub(last);
            if ahead == 0 || ahead > u32::MAX / 2 {
                // Late or repeated, unless they rejoined and started counting again.
                if last.wrapping_sub(seq) < 500 {
                    return Ok(());
                }
            } else if (2..=4).contains(&ahead) && stream.last_packet.elapsed() < Duration::from_millis(200) {
                // A few went missing in transit: let the decoder paper over the hole.
                for _ in 1..ahead {
                    let n = stream
                        .opus
                        .decode_float(&[], &mut self.pcm[..FRAME], false)
                        .map_err(opus_err)?;
                    stream.buf.extend(&self.pcm[..n]);
                }
            }
        }
        stream.last_seq = Some(seq);
        stream.last_packet = now;
        let n = stream
            .opus
            .decode_float(packet, &mut self.pcm, false)
            .map_err(opus_err)?;
        if peak(&self.pcm[..n]) >= SPEAKING_LEVEL {
            stream.last_loud = Some(now);
        }
        stream.buf.extend(&self.pcm[..n]);
        if stream.buf.len() > MAX_BUFFER {
            let excess = stream.buf.len() - TRIM_TO;
            stream.buf.drain(..excess);
        }
        Ok(())
    }

    /// Fills `out` with the next stretch of everyone mixed together.
    pub fn mix(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        // With a crowd, only those who spoke most recently are heard.
        let cutoff = if self.streams.len() > MAX_MIXED {
            let mut loud: Vec<Option<Instant>> = self.streams.values().map(|s| s.last_loud).collect();
            loud.sort_unstable_by(|a, b| b.cmp(a));
            loud[MAX_MIXED - 1]
        } else {
            None
        };
        for stream in self.streams.values_mut() {
            if !stream.primed {
                if stream.buf.len() < PRIME {
                    continue;
                }
                stream.primed = true;
            }
            let n = out.len().min(stream.buf.len());
            let gain = if stream.last_loud >= cutoff { stream.gain } else { 0.0 };
            for (o, s) in out.iter_mut().zip(stream.buf.drain(..n)) {
                *o += s * gain;
            }
            if stream.buf.is_empty() {
                // Ran dry: wait for a cushion again before resuming.
                stream.primed = false;
            }
        }
        for o in out.iter_mut() {
            // Several people at once can exceed full scale; ease into the limit.
            if o.abs() > 0.8 {
                *o = o.signum() * (0.8 + 0.2 * ((o.abs() - 0.8) / 0.2).tanh());
            }
        }
        self.streams
            .retain(|_, s| s.last_packet.elapsed() < Duration::from_secs(10));
    }

    /// Who has been audible in the last moment.
    pub fn speaking(&self) -> Vec<K> {
        self.streams
            .iter()
            .filter(|(_, s)| s.last_loud.is_some_and(|t| t.elapsed() < SPEAKING_HOLD))
            .map(|(k, _)| *k)
            .collect()
    }
}

/// Changes sample rate by linear interpolation. Plenty for speech.
pub struct Resampler {
    step: f64,
    pos: f64,
    prev: f32,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self {
            step: from as f64 / to as f64,
            pos: 0.0,
            prev: 0.0,
        }
    }

    pub fn process(&mut self, input: &[f32], out: &mut impl Extend<f32>) {
        if self.step == 1.0 {
            out.extend(input.iter().copied());
            return;
        }
        // `pos` is measured from `prev`, the sample just before `input[0]`.
        let at = |i: usize, prev: f32| if i == 0 { prev } else { input[i - 1] };
        while self.pos < input.len() as f64 {
            let i = self.pos as usize;
            let frac = (self.pos - i as f64) as f32;
            let a = at(i, self.prev);
            let b = input[i];
            out.extend(std::iter::once(a + (b - a) * frac));
            self.pos += self.step;
        }
        self.pos -= input.len() as f64;
        if let Some(last) = input.last() {
            self.prev = *last;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(samples: usize, offset: usize) -> Vec<f32> {
        (0..samples)
            .map(|i| ((i + offset) as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn voice_survives_the_round_trip() {
        let mut enc = Encoder::new().unwrap();
        let mut mixer = Mixer::<u8>::default();
        let mut seq = 0;
        let mut heard = Vec::new();
        // Awkward chunk sizes, the way a sound card delivers them.
        for chunk in 0..100 {
            let mut packets = Vec::new();
            enc.push(&tone(441, chunk * 441), |p, level| {
                assert!(level > 0.4);
                packets.push(p.to_vec());
            })
            .unwrap();
            for p in packets {
                seq += 1;
                // Lose one packet along the way.
                if seq != 20 {
                    mixer.push(7, seq, &p).unwrap();
                }
            }
            let mut out = vec![0.0; 441];
            mixer.mix(&mut out);
            heard.extend(out);
        }
        assert_eq!(seq, 45);
        assert_eq!(mixer.speaking(), vec![7]);
        let loud = heard.iter().filter(|s| s.abs() > 0.1).count();
        assert!(loud > heard.len() / 3, "only {loud} of {} samples audible", heard.len());
        assert!(peak(&heard) <= 1.0);
    }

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
    fn mixing_stays_in_range() {
        let mut mixer = Mixer::<u8>::default();
        for peer in 0..6 {
            let mut enc = Encoder::new().unwrap();
            let mut seq = 0;
            for chunk in 0..10 {
                let mut packets = Vec::new();
                enc.push(&tone(FRAME, chunk * FRAME), |p, _| packets.push(p.to_vec()))
                    .unwrap();
                for p in packets {
                    seq += 1;
                    mixer.push(peer, seq, &p).unwrap();
                }
            }
        }
        let mut out = vec![0.0; FRAME * 4];
        mixer.mix(&mut out);
        assert!(peak(&out) > 0.8 && peak(&out) <= 1.0);
    }

    #[test]
    fn resampler_keeps_duration() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (16_000, 48_000), (48_000, 48_000)] {
            let mut r = Resampler::new(from, to);
            let mut out = Vec::new();
            for chunk in 0..50 {
                r.process(&tone(from as usize / 50, chunk), &mut out);
            }
            let want = to as i64;
            assert!((out.len() as i64 - want).abs() <= 2, "{from}->{to}: {} samples", out.len());
            assert!(peak(&out) <= 0.51);
        }
    }
}
