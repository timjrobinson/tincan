//! H.264 through OpenH264, set up for a screen sent live: no frame waits for a later one,
//! key frames only when asked for, and the work spread over a few threads.

use anyhow::{anyhow, bail, Result};
use openh264::{
    encoder::{BitRate, Complexity, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType, VuiConfig},
    formats::YUVSlices,
    OpenH264API, Timestamp,
};
use openh264_sys2::{SEncParamExt, ENCODER_OPTION_SVC_ENCODE_PARAM_EXT, SM_FIXEDSLCNUM_SLICE};

use crate::convert::Planes;

/// Bits per second for a picture this size this often: about 6 Mbit/s for 1080p at 60, 9 for
/// 1440p, 4 for 1080p at 30. Everyone watching is sent this much.
pub fn bitrate_for(width: usize, height: usize, fps: u32) -> u32 {
    let size = (width * height) as f64 / (1920.0 * 1080.0);
    let rate = if fps > 30 { 1.0 } else { 0.65 };
    ((6_000_000.0 * size.powf(0.75) * rate) as u32).clamp(500_000, 20_000_000)
}

pub struct Encoder {
    inner: openh264::encoder::Encoder,
    size: (usize, usize),
    threads: u16,
    /// Whether the encoder has been told to cut each picture into slices, one a thread.
    sliced: bool,
    out: Vec<u8>,
}

impl Encoder {
    /// For pictures of one size, `fps` of them a second.
    pub fn new(width: usize, height: usize, fps: u32, threads: usize) -> Result<Self> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_for(width, height, fps)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::CameraVideoRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .complexity(Complexity::Low)
            // Keeps to the bit rate when the picture changes faster than it allows for.
            .skip_frames(true)
            .vui(VuiConfig::bt709());
        let inner = openh264::encoder::Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|err| anyhow!("could not start the video encoder: {err}"))?;
        Ok(Self {
            inner,
            size: (width, height),
            threads: threads.clamp(1, 8) as u16,
            sliced: false,
            out: Vec::new(),
        })
    }

    /// Encodes one picture taken `ms` after the first. `key` asks for one that can be
    /// decoded without those before it. Gives whether it is one and its bytes (Annex B),
    /// or nothing when the encoder left the picture out to keep to its bit rate.
    pub fn encode(&mut self, picture: &Planes, ms: u64, key: bool) -> Result<Option<(bool, &[u8])>> {
        if (picture.width, picture.height) != self.size {
            bail!("the picture changed size");
        }
        let (w, h) = self.size;
        let source = YUVSlices::new((&picture.y, &picture.u, &picture.v), (w, h), (w, w / 2, w / 2));
        let mut key = key;
        if !self.sliced {
            self.sliced = true;
            // The encoder only uses more than one thread on a picture cut into slices,
            // and can only be told to once it is running: so the first picture is encoded
            // once for nothing.
            if self.threads > 1 {
                self.inner.encode(&source).map_err(|err| anyhow!("{err}"))?;
                self.slice();
            }
            key = true;
        }
        if key {
            self.inner.force_intra_frame();
        }
        let stream = self
            .inner
            .encode_at(&source, Timestamp::from_millis(ms))
            .map_err(|err| anyhow!("could not encode: {err}"))?;
        let kind = stream.frame_type();
        self.out.clear();
        stream.write_vec(&mut self.out);
        if self.out.is_empty() || matches!(kind, FrameType::Skip | FrameType::Invalid) {
            return Ok(None);
        }
        Ok(Some((kind == FrameType::IDR, &self.out)))
    }

    fn slice(&mut self) {
        let mut params = SEncParamExt::default();
        // SAFETY: the encoder is initialised (it has encoded a frame), and both options
        // take a pointer to exactly this structure.
        unsafe {
            let raw = self.inner.raw_api();
            if raw.get_option(ENCODER_OPTION_SVC_ENCODE_PARAM_EXT, (&raw mut params).cast()) != 0 {
                return;
            }
            params.iMultipleThreadIdc = self.threads;
            params.sSpatialLayers[0].sSliceArgument.uiSliceMode = SM_FIXEDSLCNUM_SLICE;
            params.sSpatialLayers[0].sSliceArgument.uiSliceNum = self.threads as u32;
            // If it is refused the encoder carries on as it was, on one thread.
            raw.set_option(ENCODER_OPTION_SVC_ENCODE_PARAM_EXT, (&raw mut params).cast());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::Converter;
    use openh264::{decoder::Decoder, formats::YUVSource};

    /// A picture with something in it that moves from frame to frame.
    fn picture(width: usize, height: usize, step: usize) -> Vec<u8> {
        let mut frame = vec![0u8; width * height * 4];
        for (i, pixel) in frame.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i % width, i / width);
            let inside = (x + width - step * 4) % width < 64 && (40..104).contains(&y);
            let colour = if inside { [40, 200, 250] } else { [(x / 4) as u8, (y / 2) as u8, 90] };
            pixel[..3].copy_from_slice(&colour);
        }
        frame
    }

    #[test]
    fn what_is_encoded_decodes_to_the_same_picture() {
        let (w, h) = (640, 360);
        for threads in [1, 4] {
            let mut converter = Converter::new(2);
            let mut encoder = Encoder::new(w, h, 60, threads).unwrap();
            let mut decoder = Decoder::new().unwrap();
            let mut keys = 0;
            let mut shown = 0;
            for step in 0..30 {
                let planes = converter.convert(&picture(w, h, step), w * 4, w, h, 1440);
                // The first is a key frame without asking; another is asked for midway.
                let Some((key, data)) = encoder.encode(planes, step as u64 * 16, step == 20).unwrap() else {
                    continue;
                };
                assert_eq!(key, step == 0 || step == 20, "frame {step}");
                assert_eq!(&data[..4], &[0, 0, 0, 1], "not Annex B");
                keys += key as usize;
                let Some(decoded) = decoder.decode(data).unwrap() else {
                    continue;
                };
                shown += 1;
                assert_eq!(decoded.dimensions(), (w, h));
                // Close to what went in: the luma of the picture as a whole.
                let stride = decoded.strides().0;
                let mut error = 0u64;
                for (row, sent) in decoded.y().chunks(stride).zip(planes.y.chunks(w)) {
                    for (a, b) in row[..w].iter().zip(sent) {
                        error += (*a as i64 - *b as i64).unsigned_abs();
                    }
                }
                let mean = error as f64 / (w * h) as f64;
                assert!(mean < 6.0, "frame {step} is off by {mean:.1} a pixel");
            }
            assert_eq!(keys, 2);
            assert!(shown >= 25, "only {shown} frames came out");
        }
    }

    #[test]
    fn bit_rates_stay_modest() {
        assert_eq!(bitrate_for(1920, 1080, 60), 6_000_000);
        assert!((9_000_000..9_500_000).contains(&bitrate_for(2560, 1440, 60)));
        assert!((3_000_000..3_500_000).contains(&bitrate_for(1280, 720, 60)));
        assert_eq!(bitrate_for(1920, 1080, 30), 3_900_000);
    }
}
