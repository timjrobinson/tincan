//! One channel out of a microphone's several. Mono and stereo are averaged. An interface
//! with more inputs than that usually has the microphone on one of them and nothing on
//! the rest, where an average would be too quiet to hear by that many times: there the
//! input that carries the sound is followed instead.

/// More inputs than this are not looked at.
const MAX_CHANNELS: usize = 32;
/// How fast an input's loudness is followed: about 40 ms at 48 kHz.
const SMOOTH: f32 = 1.0 / 2048.0;
/// Another input takes over once it is this many times as loud (in power).
const TAKE_OVER: f32 = 4.0;

pub(crate) struct Downmix {
    channels: usize,
    power: [f32; MAX_CHANNELS],
    lead: usize,
}

impl Downmix {
    pub fn new(channels: usize) -> Self {
        Self {
            channels: channels.max(1),
            power: [0.0; MAX_CHANNELS],
            lead: 0,
        }
    }

    /// The mono sample for one frame, given the sample of each of its channels in order.
    /// Does not allocate: it runs on the sound card's thread.
    pub fn frame(&mut self, samples: impl Iterator<Item = f32>) -> f32 {
        if self.channels <= 2 {
            let (mut sum, mut n) = (0.0, 0);
            for s in samples {
                sum += s;
                n += 1;
            }
            return if n == 0 { 0.0 } else { sum / n as f32 };
        }
        let mut out = 0.0;
        for (i, s) in samples.take(MAX_CHANNELS).enumerate() {
            self.power[i] += (s * s - self.power[i]) * SMOOTH;
            if i == self.lead {
                out = s;
            }
        }
        let used = self.channels.min(MAX_CHANNELS);
        let mut best = self.lead;
        for i in 0..used {
            if self.power[i] > self.power[best] {
                best = i;
            }
        }
        if self.power[best] > self.power[self.lead] * TAKE_OVER + 1e-9 {
            self.lead = best;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{peak, tone};

    #[test]
    fn stereo_is_averaged() {
        let mut mix = Downmix::new(2);
        assert_eq!(mix.frame([0.5, 0.1].into_iter()), 0.3);
        assert_eq!(Downmix::new(1).frame([0.25].into_iter()), 0.25);
    }

    #[test]
    fn a_microphone_on_one_of_eight_inputs_keeps_its_level() {
        let mut mix = Downmix::new(8);
        let voice = tone(4800, 0);
        let out: Vec<f32> = voice
            .iter()
            .map(|s| mix.frame((0..8).map(|ch| if ch == 5 { *s } else { 0.0 })))
            .collect();
        // Found within a few milliseconds, and at full level from then on.
        assert!(peak(&out[480..]) > 0.49, "peak {}", peak(&out[480..]));
        assert_eq!(out[480..], voice[480..]);
    }

    #[test]
    fn two_equal_inputs_do_not_take_turns() {
        let mut mix = Downmix::new(4);
        let voice = tone(9600, 0);
        for s in &voice {
            // The second is a little louder, not enough to take over.
            mix.frame([*s, *s * 1.2, 0.0, 0.0].into_iter());
            assert_eq!(mix.lead, 0);
        }
    }
}
