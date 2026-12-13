//! Sample rate conversion by linear interpolation, which is plenty for speech. Going down
//! in rate the input is first low-passed, or everything above half the new rate would
//! fold back into the audible range (a 96 kHz microphone, say).

/// One second-order low-pass section.
#[derive(Clone, Copy)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    /// `cutoff` as a fraction of the sample rate.
    fn low_pass(cutoff: f64, q: f64) -> Self {
        let w = std::f64::consts::TAU * cutoff;
        let alpha = w.sin() / (2.0 * q);
        let cos = w.cos();
        let a0 = 1.0 + alpha;
        Self {
            b: [
                ((1.0 - cos) / 2.0 / a0) as f32,
                ((1.0 - cos) / a0) as f32,
                ((1.0 - cos) / 2.0 / a0) as f32,
            ],
            a: [(-2.0 * cos / a0) as f32, ((1.0 - alpha) / a0) as f32],
            z: [0.0; 2],
        }
    }

    fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The three sections of a sixth-order Butterworth filter.
const SECTIONS: [f64; 3] = [0.517_638_09, std::f64::consts::FRAC_1_SQRT_2, 1.931_851_65];
/// Where the low-pass starts to cut, as a fraction of the rate converted to.
const CUTOFF: f64 = 0.4;

pub struct Resampler {
    step: f64,
    pos: f64,
    prev: f32,
    /// Only when the rate goes down.
    filter: Option<[Biquad; 3]>,
}

impl Resampler {
    /// A rate of zero, which no device should report, is taken as one rather than hanging.
    pub fn new(from: u32, to: u32) -> Self {
        let (from, to) = (from.max(1), to.max(1));
        let filter = (from > to)
            .then(|| SECTIONS.map(|q| Biquad::low_pass(CUTOFF * to as f64 / from as f64, q)));
        Self {
            step: from as f64 / to as f64,
            pos: 0.0,
            prev: 0.0,
            filter,
        }
    }

    pub fn process(&mut self, input: &[f32], out: &mut impl Extend<f32>) {
        if self.step == 1.0 {
            out.extend(input.iter().copied());
            return;
        }
        // `pos` is measured from `prev`, the sample just before `input[0]`. Samples are
        // filtered as they are reached, each exactly once and in order.
        let mut filter = self.filter;
        let mut clean = |x: f32| match &mut filter {
            Some(sections) => sections.iter_mut().fold(x, |x, s| s.run(x)),
            None => x,
        };
        let mut a = self.prev;
        let mut at = 0;
        let mut b = match input.first() {
            Some(first) => clean(*first),
            None => return,
        };
        while self.pos < input.len() as f64 {
            let i = self.pos as usize;
            while at < i {
                at += 1;
                a = b;
                b = clean(input[at]);
            }
            let frac = (self.pos - i as f64) as f32;
            out.extend(std::iter::once(a + (b - a) * frac));
            self.pos += self.step;
        }
        while at + 1 < input.len() {
            at += 1;
            b = clean(input[at]);
        }
        self.pos -= input.len() as f64;
        self.prev = b;
        self.filter = filter;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{peak, tone};

    fn sine(hz: f32, rate: u32, samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|i| (i as f32 * hz * std::f32::consts::TAU / rate as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn keeps_duration() {
        for (from, to) in [
            (44_100, 48_000),
            (48_000, 44_100),
            (16_000, 48_000),
            (48_000, 48_000),
        ] {
            let mut r = Resampler::new(from, to);
            let mut out = Vec::new();
            for chunk in 0..50 {
                r.process(
                    &tone(from as usize / 50, chunk * (from as usize / 50)),
                    &mut out,
                );
            }
            let want = to as i64;
            assert!(
                (out.len() as i64 - want).abs() <= 2,
                "{from}->{to}: {} samples",
                out.len()
            );
            assert!(peak(&out) <= 0.51, "{from}->{to}: peak {}", peak(&out));
        }
    }

    #[test]
    fn chunking_does_not_change_the_result() {
        let input = sine(700.0, 96_000, 9_600);
        let mut whole = Vec::new();
        Resampler::new(96_000, 48_000).process(&input, &mut whole);
        let mut pieces = Vec::new();
        let mut r = Resampler::new(96_000, 48_000);
        for chunk in input.chunks(37) {
            r.process(chunk, &mut pieces);
        }
        assert_eq!(whole.len(), pieces.len());
        for (a, b) in whole.iter().zip(&pieces) {
            assert!((a - b).abs() < 1e-4);
        }
    }

    #[test]
    fn going_down_keeps_speech_and_drops_what_would_fold_back() {
        // 30 kHz at 96 kHz would come out as an 18 kHz whistle at 48 kHz.
        let mut out = Vec::new();
        Resampler::new(96_000, 48_000).process(&sine(30_000.0, 96_000, 19_200), &mut out);
        assert!(
            peak(&out[2_400..]) < 0.05,
            "{} of 0.5 got through",
            peak(&out[2_400..])
        );
        let mut out = Vec::new();
        Resampler::new(96_000, 48_000).process(&sine(1_000.0, 96_000, 19_200), &mut out);
        let level = peak(&out[2_400..]);
        assert!((0.47..=0.52).contains(&level), "1 kHz came out at {level}");
    }

    #[test]
    fn a_rate_of_zero_does_not_hang() {
        let mut out = Vec::new();
        Resampler::new(48_000, 0).process(&[0.1; 480], &mut out);
        Resampler::new(0, 48_000).process(&[0.1; 4], &mut out);
        assert!(!out.is_empty());
    }
}
