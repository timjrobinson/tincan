//! What is played: each speaker's packets are decoded into a small buffer of their own
//! (60 ms before it starts playing, 240 ms at most), and the buffers are added together
//! with a soft limit.
//!
//! Packets carry a number that goes up by one. A hole of a few is filled in (the last
//! missing frame from the copy the next packet carries, the others guessed); a packet
//! from the past is dropped, unless the speaker has started counting again, which is what
//! leaving and rejoining a channel, or restarting the app, looks like from here.
//!
//! `mix` neither allocates nor sorts. It is still not called from a sound card's callback:
//! the device layer runs it on a thread of its own, since `push` holds the same lock
//! while it decodes.

use std::{
    collections::{hash_map::Entry, HashMap, VecDeque},
    hash::Hash,
    time::{Duration, Instant},
};

use anyhow::Result;

use crate::{codec::Decoder, peak, FRAME, SPEAKING_HOLD, SPEAKING_LEVEL};

/// Start playing a stream once this much is buffered, to ride out uneven arrival.
const PRIME: usize = FRAME * 3;
/// Never sit further behind real time than this.
const MAX_BUFFER: usize = FRAME * 12;
const TRIM_TO: usize = FRAME * 4;
/// How many people are mixed at once. Past this it is noise anyway, and the cost of a crowd
/// all sending at once stays bounded.
const MAX_MIXED: usize = 8;
/// The longest hole that is filled in rather than skipped, in packets.
const MAX_HOLE: u32 = 4;
/// A hole is only filled if the packet before it came this recently: otherwise it was
/// silence (which is not sent) and not loss.
const HOLE_WITHIN: Duration = Duration::from_millis(200);
/// A packet from the past after this long without any is a new start, not a late one.
const RESTART_AFTER: Duration = Duration::from_secs(1);
/// So is one this far behind,
const RESTART_BEHIND: u32 = 500;
/// and so is this many in a row from the past, each following the one before: packets
/// arriving late do not come in order like that.
const RESTART_RUN: u32 = 3;
/// A speaker not heard from for this long is forgotten.
const FORGET_AFTER: Duration = Duration::from_secs(10);

struct Stream {
    opus: Decoder,
    buf: VecDeque<f32>,
    primed: bool,
    last_seq: Option<u32>,
    /// The last packet that was dropped for being from the past, and how many such came
    /// one after the other.
    stale: Option<(u32, u32)>,
    last_loud: Option<Instant>,
    last_packet: Instant,
    /// How loud the listener wants this speaker: 1.0 is as sent.
    gain: f32,
    /// Tells apart speakers who were last loud at the same moment, or never.
    order: u64,
}

impl Stream {
    /// What decides who is heard in a crowd: the most recently loud first.
    fn rank(&self) -> (Option<Instant>, u64) {
        (self.last_loud, self.order)
    }

    /// The speaker started over: nothing of before is of use.
    fn restart(&mut self) {
        self.opus.reset();
        self.buf.clear();
        self.primed = false;
        self.last_seq = None;
        self.stale = None;
    }
}

/// Decodes what each peer sends and mixes it into one signal for the speakers.
pub struct Mixer<K> {
    streams: HashMap<K, Stream>,
    pcm: Vec<f32>,
    made: u64,
}

impl<K: Eq + Hash + Copy> Default for Mixer<K> {
    fn default() -> Self {
        Self {
            streams: HashMap::new(),
            pcm: vec![0.0; FRAME * 6],
            made: 0,
        }
    }
}

impl<K: Eq + Hash + Copy> Mixer<K> {
    /// Forgets everyone, and everything of theirs still waiting to be played.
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
        self.push_at(peer, seq, packet, Instant::now())
    }

    pub(crate) fn push_at(&mut self, peer: K, seq: u32, packet: &[u8], now: Instant) -> Result<()> {
        let stream = match self.streams.entry(peer) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                self.made += 1;
                entry.insert(Stream {
                    opus: Decoder::new()?,
                    // Never grown while playing.
                    buf: VecDeque::with_capacity(MAX_BUFFER + self.pcm.len()),
                    primed: false,
                    last_seq: None,
                    stale: None,
                    last_loud: None,
                    last_packet: now,
                    gain: 1.0,
                    order: self.made,
                })
            }
        };
        let quiet = now.saturating_duration_since(stream.last_packet);
        if let Some(last) = stream.last_seq {
            let ahead = seq.wrapping_sub(last);
            if ahead == 0 || ahead > u32::MAX / 2 {
                // From the past: late or repeated, unless they started counting again.
                let run = match stream.stale {
                    Some((before, run)) if seq == before.wrapping_add(1) => run + 1,
                    _ => 1,
                };
                stream.stale = Some((seq, run));
                let behind = last.wrapping_sub(seq);
                if quiet < RESTART_AFTER && behind < RESTART_BEHIND && run < RESTART_RUN {
                    return Ok(());
                }
                stream.restart();
            } else if (2..=MAX_HOLE).contains(&ahead) && quiet < HOLE_WITHIN {
                // A few went missing in transit. The packet in hand carries a copy of the
                // one just before it; anything earlier the decoder papers over.
                for missing in 1..ahead {
                    let n = if missing == ahead - 1 {
                        stream.opus.recover(packet, &mut self.pcm)?
                    } else {
                        stream.opus.conceal(&mut self.pcm)?
                    };
                    stream.buf.extend(&self.pcm[..n]);
                }
            } else if ahead > MAX_HOLE && quiet < HOLE_WITHIN {
                // Too many to fill in, but the one just before this is still in hand.
                let n = stream.opus.recover(packet, &mut self.pcm)?;
                stream.buf.extend(&self.pcm[..n]);
            }
        }
        stream.stale = None;
        stream.last_seq = Some(seq);
        stream.last_packet = now;
        let n = stream.opus.decode(packet, &mut self.pcm)?;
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

    /// The rank a stream has to reach to be heard: that of the last of the `MAX_MIXED`
    /// most recently loud. `None` while there are few enough for all to be heard.
    fn cutoff(&self) -> Option<(Option<Instant>, u64)> {
        if self.streams.len() <= MAX_MIXED {
            return None;
        }
        // The best ranks so far, highest first.
        let mut top = [(None, 0); MAX_MIXED];
        let mut held = 0;
        for stream in self.streams.values() {
            let rank = stream.rank();
            let at = top[..held].iter().position(|t| rank > *t).unwrap_or(held);
            if at < MAX_MIXED {
                held = (held + 1).min(MAX_MIXED);
                top.copy_within(at..held - 1, at + 1);
                top[at] = rank;
            }
        }
        Some(top[MAX_MIXED - 1])
    }

    /// Fills `out` with the next stretch of everyone mixed together.
    pub fn mix(&mut self, out: &mut [f32]) {
        self.mix_at(out, Instant::now())
    }

    pub(crate) fn mix_at(&mut self, out: &mut [f32], now: Instant) {
        out.fill(0.0);
        // With a crowd, only those who spoke most recently are heard.
        let cutoff = self.cutoff();
        for stream in self.streams.values_mut() {
            if !stream.primed {
                if stream.buf.len() < PRIME {
                    continue;
                }
                stream.primed = true;
            }
            let n = out.len().min(stream.buf.len());
            let heard = cutoff.is_none_or(|cutoff| stream.rank() >= cutoff);
            let gain = if heard { stream.gain } else { 0.0 };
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
            .retain(|_, s| now.saturating_duration_since(s.last_packet) < FORGET_AFTER);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{tone, Encoder};

    /// `frames` packets of a tone at `level` times the usual loudness.
    fn packets(frames: usize, level: f32) -> Vec<Vec<u8>> {
        let mut enc = Encoder::new().unwrap();
        let mut out = Vec::new();
        let samples: Vec<f32> = tone(FRAME * frames, 0).iter().map(|s| s * level).collect();
        enc.push(&samples, |p, _| out.push(p.to_vec())).unwrap();
        assert_eq!(out.len(), frames);
        out
    }

    /// Plays `blocks` frames and returns the loudest sample of each.
    fn play(mixer: &mut Mixer<u8>, blocks: usize, now: Instant) -> Vec<f32> {
        (0..blocks)
            .map(|_| {
                let mut out = [0.0; FRAME];
                mixer.mix_at(&mut out, now);
                peak(&out)
            })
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
        assert!(
            loud > heard.len() / 3,
            "only {loud} of {} samples audible",
            heard.len()
        );
        assert!(peak(&heard) <= 1.0);
    }

    #[test]
    fn mixing_stays_in_range() {
        let mut mixer = Mixer::<u8>::default();
        for peer in 0..6 {
            for (seq, p) in packets(10, 1.0).iter().enumerate() {
                mixer.push(peer, seq as u32 + 1, p).unwrap();
            }
        }
        let mut out = vec![0.0; FRAME * 4];
        mixer.mix(&mut out);
        assert!(peak(&out) > 0.8 && peak(&out) <= 1.0);
    }

    /// Someone who leaves a channel and comes straight back starts counting from the
    /// beginning again. They must be heard at once, not after their count passes the old one.
    #[test]
    fn a_speaker_who_starts_counting_again_is_heard() {
        let voice = packets(100, 1.0);
        let now = Instant::now();
        let mut mixer = Mixer::<u8>::default();
        for (i, p) in voice.iter().enumerate() {
            mixer.push_at(1, i as u32 + 1, p, now).unwrap();
            play(&mut mixer, 1, now);
        }
        play(&mut mixer, 10, now);
        // Straight away, with no pause to go by.
        let mut heard = Vec::new();
        for (i, p) in voice.iter().enumerate() {
            mixer.push_at(1, i as u32 + 1, p, now).unwrap();
            heard.extend(play(&mut mixer, 1, now));
        }
        let audible = heard.iter().filter(|level| **level > 0.3).count();
        assert!(
            audible >= 90,
            "{audible} of 100 frames audible after rejoining"
        );

        // And after a pause, from the very first packet.
        let later = now + Duration::from_secs(3);
        mixer.push_at(1, 1, &voice[0], later).unwrap();
        assert_eq!(mixer.streams[&1].last_seq, Some(1));
        assert_eq!(mixer.streams[&1].buf.len(), FRAME);
    }

    #[test]
    fn late_and_repeated_packets_are_dropped() {
        let voice = packets(12, 1.0);
        let now = Instant::now();
        let mut mixer = Mixer::<u8>::default();
        // 3 and 4 swap places on the way, 6 arrives twice, and 2 turns up again at the end.
        for seq in [1u32, 2, 4, 3, 5, 6, 6, 7, 8, 2, 9, 10] {
            mixer
                .push_at(1, seq, &voice[seq as usize - 1], now)
                .unwrap();
        }
        let stream = &mixer.streams[&1];
        assert_eq!(stream.last_seq, Some(10));
        // Ten frames' worth: the hole at 3 was filled when 4 came, and nothing was added
        // for the late 3, the second 6 or the stray 2.
        assert_eq!(stream.buf.len(), FRAME * 10);
        let levels = play(&mut mixer, 10, now);
        assert!(levels.iter().skip(1).all(|l| *l > 0.3), "{levels:?}");
    }

    #[test]
    fn a_long_silence_is_not_filled_in() {
        let voice = packets(8, 1.0);
        let now = Instant::now();
        let mut mixer = Mixer::<u8>::default();
        mixer.push_at(1, 1, &voice[0], now).unwrap();
        // Three numbers on, but half a second later: that was silence, not loss.
        mixer
            .push_at(1, 4, &voice[1], now + Duration::from_millis(500))
            .unwrap();
        assert_eq!(mixer.streams[&1].buf.len(), FRAME * 2);
        // The same hole straight away is loss, and is filled.
        mixer.push_at(2, 1, &voice[0], now).unwrap();
        mixer
            .push_at(2, 4, &voice[1], now + Duration::from_millis(60))
            .unwrap();
        assert_eq!(mixer.streams[&2].buf.len(), FRAME * 4);
    }

    #[test]
    fn a_backlog_is_trimmed() {
        let voice = packets(40, 1.0);
        let now = Instant::now();
        let mut mixer = Mixer::<u8>::default();
        for (i, p) in voice.iter().enumerate() {
            mixer.push_at(1, i as u32 + 1, p, now).unwrap();
            assert!(mixer.streams[&1].buf.len() <= MAX_BUFFER);
        }
        // Cut back to the newest when it overflowed, and never allowed to grow.
        let stream = &mixer.streams[&1];
        assert!(stream.buf.len() >= TRIM_TO && stream.buf.len() <= MAX_BUFFER);
        assert!(stream.buf.capacity() >= MAX_BUFFER);
    }

    #[test]
    fn volume_is_per_speaker() {
        let voice = packets(6, 0.5);
        let now = Instant::now();
        let level = |gain: f32| {
            let mut mixer = Mixer::<u8>::default();
            for (i, p) in voice.iter().enumerate() {
                mixer.push_at(1, i as u32 + 1, p, now).unwrap();
            }
            mixer.set_gain(1, gain);
            let mut out = vec![0.0; FRAME * 6];
            mixer.mix_at(&mut out, now);
            peak(&out[FRAME * 2..])
        };
        let as_sent = level(1.0);
        assert!((0.2..0.3).contains(&as_sent), "{as_sent}");
        assert!((level(2.0) / as_sent - 2.0).abs() < 0.05);
        assert_eq!(level(0.0), 0.0);
        // Out of range is brought back in.
        assert!((level(100.0) / as_sent - 4.0).abs() < 0.3);
    }

    #[test]
    fn only_the_eight_most_recent_speakers_are_heard() {
        let loud = packets(6, 1.0);
        let now = Instant::now();
        let mut mixer = Mixer::<u8>::default();
        // Twelve people, each last loud a little later than the one before.
        for peer in 0..12u8 {
            for (i, p) in loud.iter().enumerate() {
                let at = now + Duration::from_millis(peer as u64);
                mixer.push_at(peer, i as u32 + 1, p, at).unwrap();
            }
        }
        let cutoff = mixer.cutoff().unwrap();
        let heard: Vec<u8> = (0..12)
            .filter(|p| mixer.streams[p].rank() >= cutoff)
            .collect();
        assert_eq!(heard, vec![4, 5, 6, 7, 8, 9, 10, 11]);
        // Everyone's buffer is used up all the same, so nobody falls behind unheard.
        let mut out = vec![0.0; FRAME * 6];
        mixer.mix_at(&mut out, now);
        assert!(mixer.streams.values().all(|s| s.buf.is_empty()));
    }

    /// With fewer than eight ever loud, the rest used to be let through all at once.
    #[test]
    fn a_quiet_crowd_is_cut_off_too() {
        let quiet = packets(6, 0.01);
        let loud = packets(6, 1.0);
        let now = Instant::now();
        let mut mixer = Mixer::<u8>::default();
        for peer in 0..20u8 {
            let voice = if peer < 3 { &loud } else { &quiet };
            for (i, p) in voice.iter().enumerate() {
                mixer.push_at(peer, i as u32 + 1, p, now).unwrap();
            }
        }
        assert_eq!(
            mixer
                .streams
                .values()
                .filter(|s| s.last_loud.is_some())
                .count(),
            3
        );
        let cutoff = mixer.cutoff().unwrap();
        let heard: Vec<u8> = (0..20)
            .filter(|p| mixer.streams[p].rank() >= cutoff)
            .collect();
        assert_eq!(heard.len(), MAX_MIXED);
        assert!([0, 1, 2].iter().all(|p| heard.contains(p)));
    }

    #[test]
    fn a_silent_speaker_is_forgotten() {
        let voice = packets(2, 1.0);
        let now = Instant::now();
        let mut mixer = Mixer::<u8>::default();
        mixer.push_at(1, 1, &voice[0], now).unwrap();
        play(&mut mixer, 1, now + Duration::from_secs(9));
        assert_eq!(mixer.streams.len(), 1);
        play(&mut mixer, 1, now + Duration::from_secs(11));
        assert!(mixer.streams.is_empty());
    }
}
