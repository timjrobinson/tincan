//! H.264, set up for a screen sent live: no frame waits for a later one and key frames
//! come only when asked for. On the graphics card where there is one that can (`nvenc`
//! for NVIDIA's, `vaapi` and `amf` for AMD's), otherwise through OpenH264 with the work spread over a few threads.

use anyhow::{anyhow, bail, Result};
use openh264::{
    encoder::{BitRate, Complexity, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType, VuiConfig},
    formats::YUVSlices,
    OpenH264API, Timestamp,
};
use openh264_sys2::{SEncParamExt, ENCODER_OPTION_SVC_ENCODE_PARAM_EXT, SM_FIXEDSLCNUM_SLICE};

pub use crate::encoded::{bitrate_for, Encoded};
use crate::convert::Planes;

/// Set to anything, keeps the graphics card out of it: for comparing, and for a card
/// whose encoder misbehaves.
const SOFTWARE_ONLY: &str = "TINCAN_SOFTWARE_ENCODER";

/// Whether pictures will be encoded by the graphics card on this computer.
pub fn hardware() -> bool {
    card().is_some()
}

/// Which encoder this computer gets, in words, and for a graphics card passed over, why.
pub fn describe() -> String {
    match card() {
        Some(Card::Nvidia) => "the graphics card (NVIDIA)".into(),
        Some(Card::Amd) => "the graphics card (AMD, or another through the same interface)".into(),
        None if std::env::var_os(SOFTWARE_ONLY).is_some() => "software, as asked".into(),
        None => format!(
            "software (no NVIDIA encoder; the other: {})",
            crate::amd::problem().unwrap_or("fine")
        ),
    }
}

#[derive(Clone, Copy)]
enum Card {
    Nvidia,
    /// On Linux this is VA-API, which is also how Intel's encoder is reached.
    Amd,
}

/// The graphics card's encoder to use, if there is one that works: each is tried once to
/// find out.
fn card() -> Option<Card> {
    if std::env::var_os(SOFTWARE_ONLY).is_some() {
        None
    } else if crate::nvenc::available() {
        Some(Card::Nvidia)
    } else if crate::amd::problem().is_none() {
        Some(Card::Amd)
    } else {
        None
    }
}

pub struct Encoder(Kind);

enum Kind {
    Software(Box<Software>),
    Nvidia(crate::nvenc::Encoder),
    Amd(crate::amd::Encoder),
}

impl Encoder {
    /// For pictures of one size, `fps` of them a second. `threads` is for the software
    /// encoder, which is what this is if the graphics card cannot do it.
    pub fn new(width: usize, height: usize, fps: u32, threads: usize) -> Result<Self> {
        // A card can still refuse: a picture too large for it, or all its sessions in use.
        let on_card = match card() {
            Some(Card::Nvidia) => crate::nvenc::Encoder::new(width, height, fps).map(Kind::Nvidia).ok(),
            Some(Card::Amd) => crate::amd::Encoder::new(width, height, fps).map(Kind::Amd).ok(),
            None => None,
        };
        match on_card {
            Some(kind) => Ok(Self(kind)),
            None => Self::software(width, height, fps, threads),
        }
    }

    /// One that does not use the graphics card.
    pub fn software(width: usize, height: usize, fps: u32, threads: usize) -> Result<Self> {
        Ok(Self(Kind::Software(Box::new(Software::new(width, height, fps, threads)?))))
    }

    /// Whether the graphics card is doing it.
    pub fn is_hardware(&self) -> bool {
        !matches!(self.0, Kind::Software(_))
    }

    /// Whether `encode_bgra` can be used: on a card that converts the colours itself.
    pub fn takes_bgra(&self) -> bool {
        matches!(self.0, Kind::Nvidia(_))
    }

    /// As `encode`, for a picture of the encoder's size still as the screen has it (BGRA,
    /// rows `stride` bytes apart): the graphics card converts it, which spares the
    /// processor the work. Only with `takes_bgra`.
    pub fn encode_bgra(&mut self, bgra: &[u8], stride: usize, ts: u64, key: bool) -> Result<Option<Encoded<'_>>> {
        match &mut self.0 {
            Kind::Nvidia(encoder) => encoder.encode_bgra(bgra, stride, ts, key),
            _ => bail!("this encoder takes planes"),
        }
    }

    /// Encodes one picture taken `ts` microseconds after the first. `key` asks for one
    /// that can be decoded without those before it; the first always is. Gives nothing
    /// when the encoder left the picture out to keep to its bit rate, or has nothing yet
    /// (`set_overlapped`).
    pub fn encode(&mut self, picture: &Planes, ts: u64, key: bool) -> Result<Option<Encoded<'_>>> {
        match &mut self.0 {
            Kind::Software(encoder) => encoder.encode(picture, ts, key),
            Kind::Nvidia(encoder) => encoder.encode(picture, ts, key),
            Kind::Amd(encoder) => encoder.encode(picture, ts, key),
        }
    }

    /// For a caller that cannot keep up while waiting for the graphics card: from now on
    /// each call gives the result of the picture before, and what the caller does between
    /// calls runs alongside the encoding. Does nothing to the software encoder.
    pub fn set_overlapped(&mut self, overlapped: bool) {
        match &mut self.0 {
            Kind::Software(_) => {}
            Kind::Nvidia(encoder) => encoder.set_overlapped(overlapped),
            Kind::Amd(encoder) => encoder.set_overlapped(overlapped),
        }
    }
}

struct Software {
    inner: openh264::encoder::Encoder,
    size: (usize, usize),
    threads: u16,
    /// Whether the encoder has been told to cut each picture into slices, one a thread.
    sliced: bool,
    out: Vec<u8>,
}

impl Software {
    fn new(width: usize, height: usize, fps: u32, threads: usize) -> Result<Self> {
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

    fn encode(&mut self, picture: &Planes, ts: u64, key: bool) -> Result<Option<Encoded<'_>>> {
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
            .encode_at(&source, Timestamp::from_millis(ts / 1000))
            .map_err(|err| anyhow!("could not encode: {err}"))?;
        let kind = stream.frame_type();
        self.out.clear();
        stream.write_vec(&mut self.out);
        if self.out.is_empty() || matches!(kind, FrameType::Skip | FrameType::Invalid) {
            return Ok(None);
        }
        Ok(Some(Encoded {
            key: kind == FrameType::IDR,
            ts,
            data: &self.out,
        }))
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
        let mut encoders = vec![Encoder::software(w, h, 60, 1).unwrap(), Encoder::software(w, h, 60, 4).unwrap()];
        if hardware() {
            let encoder = Encoder::new(w, h, 60, 1).unwrap();
            assert!(encoder.is_hardware());
            encoders.push(encoder);
        } else {
            println!("no graphics card encoder here: only the software one was tried");
        }
        for mut encoder in encoders {
            let mut converter = Converter::new(2);
            let mut decoder = Decoder::new().unwrap();
            let mut keys = 0;
            let mut shown = 0;
            for step in 0..30 {
                let planes = converter.convert(&picture(w, h, step), w * 4, w, h, 1440);
                // The first is a key frame without asking; another is asked for midway.
                let ts = step as u64 * 16_667;
                let Some(Encoded { key, ts: at, data }) = encoder.encode(planes, ts, step == 20).unwrap() else {
                    continue;
                };
                assert_eq!(at, ts);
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
                // And the colour, which would be wrong if the planes were misplaced.
                let stride = decoded.strides().1;
                let mut error = 0u64;
                for (row, sent) in decoded.u().chunks(stride).zip(planes.u.chunks(w / 2)) {
                    for (a, b) in row[..w / 2].iter().zip(sent) {
                        error += (*a as i64 - *b as i64).unsigned_abs();
                    }
                }
                let mean = error as f64 / (w * h / 4) as f64;
                assert!(mean < 6.0, "frame {step} is off in colour by {mean:.1} a pixel");
            }
            assert_eq!(keys, 2);
            assert!(shown >= 25, "only {shown} frames came out");
        }
    }

    /// The graphics card, given the screen as it is, has to make the colours `Converter`
    /// would have: a flat green tells BT.709 from BT.601 by some thirty levels of luma.
    #[test]
    fn the_card_converts_colours_as_we_do() {
        let (w, h) = (640, 360);
        if !Encoder::new(w, h, 60, 1).unwrap().takes_bgra() {
            println!("no graphics card here that converts colours: nothing was tried");
            return;
        }
        for colour in [[0u8, 255, 0, 255], [255, 0, 0, 255], [30, 60, 220, 255], [255, 255, 255, 255]] {
            let frame: Vec<u8> = colour.iter().copied().cycle().take(w * h * 4).collect();
            let mut converter = Converter::new(1);
            let planes = converter.convert(&frame, w * 4, w, h, 1440);
            let mut encoder = Encoder::new(w, h, 60, 1).unwrap();
            let mut decoder = Decoder::new().unwrap();
            let mut decoded = None;
            for step in 0..5 {
                let encoded = encoder.encode_bgra(&frame, w * 4, step * 16_667, false).unwrap().unwrap();
                if let Some(picture) = decoder.decode(encoded.data).unwrap() {
                    let middle = |plane: &[u8], stride: usize, w: usize, h: usize| plane[stride * (h / 2) + w / 2] as i32;
                    let (ys, us, vs) = picture.strides();
                    decoded = Some([
                        middle(picture.y(), ys, w, h),
                        middle(picture.u(), us, w / 2, h / 2),
                        middle(picture.v(), vs, w / 2, h / 2),
                    ]);
                }
            }
            let got = decoded.expect("nothing decoded");
            let want = [planes.y[0] as i32, planes.u[0] as i32, planes.v[0] as i32];
            for (got, want) in got.iter().zip(want) {
                assert!((got - want).abs() <= 3, "{colour:?} came out {got:?}, not {want:?}");
            }
        }
    }

    /// Overlapped, each call gives the picture before, with that picture's own time and
    /// kind, and nothing is lost or reordered.
    #[test]
    fn overlapped_pictures_come_one_call_late() {
        if !hardware() {
            println!("no graphics card encoder here: nothing was tried");
            return;
        }
        let (w, h) = (640, 360);
        let mut converter = Converter::new(1);
        let mut encoder = Encoder::new(w, h, 60, 1).unwrap();
        encoder.set_overlapped(true);
        let mut decoder = Decoder::new().unwrap();
        let mut shown = 0;
        for step in 0..30u64 {
            let planes = converter.convert(&picture(w, h, step as usize), w * 4, w, h, 1440);
            let encoded = encoder.encode(planes, step * 1000, step == 10).unwrap();
            if step == 0 {
                assert!(encoded.is_none());
                continue;
            }
            let encoded = encoded.expect("nothing for the picture before");
            assert_eq!(encoded.ts, (step - 1) * 1000);
            assert_eq!(encoded.key, step == 1 || step == 11, "call {step}");
            shown += decoder.decode(encoded.data).unwrap().is_some() as usize;
        }
        assert!(shown >= 27, "only {shown} decoded");
    }

    /// Looking for the other kind of card's encoder ends in an answer either way: here
    /// most often that there is none, which is the way most computers will go.
    #[test]
    fn a_card_that_is_not_there_is_passed_over() {
        match crate::amd::problem() {
            None => println!("an encoder through VA-API or AMF is here and passed its check"),
            Some(why) => println!("no encoder through VA-API or AMF: {why}"),
        }
        println!("encoding here is by {}", describe());
    }

    /// An encoder as the check sees one, with something done to each picture first.
    struct Through(Encoder, fn(&Planes) -> Planes);

    impl crate::encoded::Card for Through {
        fn encode(&mut self, picture: &Planes, ts: u64, key: bool) -> Result<Option<Encoded<'_>>> {
            let picture = (self.1)(picture);
            self.0.encode(&picture, ts, key)
        }

        fn set_overlapped(&mut self, overlapped: bool) {
            self.0.set_overlapped(overlapped);
        }
    }

    fn copy(picture: &Planes) -> Planes {
        Planes {
            width: picture.width,
            height: picture.height,
            y: picture.y.clone(),
            u: picture.u.clone(),
            v: picture.v.clone(),
        }
    }

    /// The check that an untried card's encoder has to pass lets through the encoders
    /// known to work, and stops ones that get the picture wrong.
    #[cfg(all(any(target_os = "linux", windows), target_pointer_width = "64"))]
    #[test]
    fn the_check_tells_a_good_encoder_from_a_bad_one() {
        let (w, h) = crate::check::SIZE;
        let encoder = || Encoder::new(w, h, 60, 2).unwrap();
        crate::check::proves(&mut Through(encoder(), copy)).unwrap();
        crate::check::proves(&mut Through(Encoder::software(w, h, 60, 1).unwrap(), copy)).unwrap();
        let swapped: fn(&Planes) -> Planes = |picture| Planes {
            u: picture.v.clone(),
            v: picture.u.clone(),
            ..copy(picture)
        };
        let shifted: fn(&Planes) -> Planes = |picture| {
            let mut y = picture.y.clone();
            y.rotate_left(picture.width * 40 + 24);
            Planes { y, ..copy(picture) }
        };
        let frozen: fn(&Planes) -> Planes = |picture| Planes {
            y: vec![picture.y[0]; picture.y.len()],
            ..copy(picture)
        };
        for (what, spoil) in [("colours swapped", swapped), ("moved", shifted), ("blank", frozen)] {
            let outcome = crate::check::proves(&mut Through(encoder(), spoil));
            println!("{what}: {outcome:?}");
            assert!(outcome.is_err(), "a picture {what} got through");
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
