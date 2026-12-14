//! H.264, set up for a screen sent live: no frame waits for a later one and key frames
//! come only when asked for.
//!
//! `Encoder` is the one thing callers see. It owns what is the same whatever does the
//! encoding: checking the picture's size, collecting results a call late (`overlap`),
//! and refusing to go on after a failure. The encoding itself is a `Backend`: OpenH264
//! (`software`), or a graphics card's encoder (`nvenc`, `vaapi`, `amf`), which `select`
//! picks between and `probe` checks before one that has never run is trusted.
//!
//! What has run: `software` everywhere; `nvenc` on Linux (an RTX 4090). `vaapi` and
//! `amf` have never run on a card, and nothing here has run on Windows.

#[cfg(all(feature = "card", windows, target_pointer_width = "64"))]
mod amf;
#[cfg(all(feature = "card", any(target_os = "linux", windows)))]
mod loader;
#[cfg(all(
    feature = "card",
    any(target_os = "linux", windows),
    target_pointer_width = "64"
))]
mod nvenc;
mod probe;
mod select;
#[cfg(feature = "codec")]
mod software;
#[cfg(all(feature = "card", target_os = "linux", target_pointer_width = "64"))]
mod vaapi;

pub use probe::keep_verdicts;
pub use select::{describe, hardware};

use crate::{
    error::{Error, Result},
    picture::{Frame, Planes},
};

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
#[cfg_attr(not(feature = "card"), allow(dead_code))]
pub(crate) fn level_for(width: usize, height: usize, fps: u32) -> u8 {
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

/// Whether what an encoder gave holds a key frame: a unit of type 5 (a slice of an IDR
/// picture) after a start code. For an encoder that does not say itself.
#[cfg_attr(
    not(all(feature = "card", target_os = "linux", target_pointer_width = "64")),
    allow(dead_code)
)]
pub(crate) fn holds_key_frame(annex_b: &[u8]) -> bool {
    annex_b
        .windows(4)
        .any(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && w[3] & 0x1f == 5)
}

/// A picture on its way into an encoder.
pub(crate) enum Input<'a> {
    Planes(&'a Planes),
    /// The screen as it was read, for a card that converts the colours itself.
    Bgra(Frame<'a>),
}

/// What became of a picture.
pub(crate) struct Meta {
    pub key: bool,
    pub ts: u64,
}

/// Something that encodes pictures of one size. `Encoder` only ever calls `submit` and
/// `collect` by turns, has checked the picture's size, and never calls either again
/// after one of them failed: an implementation need not leave itself in a usable state
/// when it gives an error.
pub(crate) trait Backend {
    /// What it is, for people.
    fn name(&self) -> &'static str;

    /// Whether the graphics card does it.
    fn hardware(&self) -> bool {
        true
    }

    /// Whether `Input::Bgra` is taken as well as `Input::Planes`.
    fn accepts_bgra(&self) -> bool {
        false
    }

    /// Hands a picture over, taken `ts` microseconds after the first. `key` asks for one
    /// that can be decoded without those before it; the first always is. May return
    /// before the picture is encoded.
    fn submit(&mut self, picture: Input<'_>, ts: u64, key: bool) -> anyhow::Result<()>;

    /// Waits for the picture handed over and writes what it became into `out`, replacing
    /// what was there. Nothing when the encoder left the picture out to keep to its rate.
    fn collect(&mut self, out: &mut Vec<u8>) -> anyhow::Result<Option<Meta>>;
}

pub struct Encoder {
    backend: Box<dyn Backend>,
    size: (usize, usize),
    /// See `set_overlapped`.
    overlapped: bool,
    /// A picture has been handed over whose result has not been collected.
    pending: bool,
    /// Something went wrong: the encoder is in no known state and is not used again.
    failed: bool,
    /// Why this is not the graphics card's encoder, where that needs saying.
    passed_over: Option<String>,
    out: Vec<u8>,
}

impl Encoder {
    /// For pictures of one size (both sides even), `fps` of them a second: on the
    /// graphics card if this computer has an encoder there that works and takes this
    /// stream, otherwise in software, on `threads` threads.
    pub fn new(width: usize, height: usize, fps: u32, threads: usize) -> Result<Self> {
        sized(width, height)?;
        let passed_over = match select::card() {
            // A card can still refuse: a picture too large for it, or all its sessions in use.
            Some(card) => match card.open(width, height, fps) {
                Ok(backend) => return Ok(Self::over(backend, width, height, None)),
                Err(err) => Some(format!(
                    "{} would not take this stream: {err:#}",
                    card.name()
                )),
            },
            None => select::why_software(),
        };
        Self::in_software(width, height, fps, threads, passed_over)
    }

    /// One that does not use the graphics card.
    pub fn software(width: usize, height: usize, fps: u32, threads: usize) -> Result<Self> {
        sized(width, height)?;
        Self::in_software(width, height, fps, threads, None)
    }

    #[cfg(feature = "codec")]
    fn in_software(
        width: usize,
        height: usize,
        fps: u32,
        threads: usize,
        passed_over: Option<String>,
    ) -> Result<Self> {
        let backend = software::Software::new(width, height, fps, threads)
            .map_err(|err| Error::encoder(false, err))?;
        Ok(Self::over(Box::new(backend), width, height, passed_over))
    }

    #[cfg(not(feature = "codec"))]
    fn in_software(_: usize, _: usize, _: u32, _: usize, _: Option<String>) -> Result<Self> {
        Err(Error::unsupported("this build has no software encoder"))
    }

    pub(crate) fn over(
        backend: Box<dyn Backend>,
        width: usize,
        height: usize,
        passed_over: Option<String>,
    ) -> Self {
        Self {
            backend,
            size: (width, height),
            overlapped: false,
            pending: false,
            failed: false,
            passed_over,
            out: Vec::new(),
        }
    }

    /// Whether the graphics card is doing it.
    pub fn is_hardware(&self) -> bool {
        self.backend.hardware()
    }

    /// Which encoder this is, in words, and if the graphics card was passed over, why.
    pub fn description(&self) -> String {
        match (&self.passed_over, self.is_hardware()) {
            (_, true) => format!("the graphics card ({})", self.backend.name()),
            (Some(why), false) => format!("software ({why})"),
            (None, false) => "software".into(),
        }
    }

    /// Whether `encode_bgra` can be used: on a card that converts the colours itself.
    pub fn takes_bgra(&self) -> bool {
        self.backend.accepts_bgra()
    }

    /// Encodes one picture taken `ts` microseconds after the first. `key` asks for one
    /// that can be decoded without those before it; the first always is. Gives nothing
    /// when the encoder left the picture out to keep to its bit rate, or has nothing yet
    /// (`set_overlapped`). After an error the encoder is of no more use.
    pub fn encode(&mut self, picture: &Planes, ts: u64, key: bool) -> Result<Option<Encoded<'_>>> {
        if (picture.width(), picture.height()) != self.size {
            return Err(self.error("the picture changed size"));
        }
        self.run(Input::Planes(picture), ts, key)
    }

    /// As `encode`, for a picture of the encoder's size still as the screen has it: the
    /// graphics card converts it, which spares the processor the work. Only with
    /// `takes_bgra`.
    pub fn encode_bgra(
        &mut self,
        frame: Frame<'_>,
        ts: u64,
        key: bool,
    ) -> Result<Option<Encoded<'_>>> {
        if !self.backend.accepts_bgra() {
            return Err(self.error("this encoder takes planes"));
        }
        // An odd last row or column is left off, as `Converter` leaves it off.
        if (frame.width() & !1, frame.height() & !1) != self.size {
            return Err(self.error("the picture changed size"));
        }
        self.run(Input::Bgra(frame), ts, key)
    }

    /// For a caller that cannot keep up while waiting for the graphics card: from now on
    /// each call gives the result of the picture before, and what the caller does between
    /// calls (reading the screen) runs alongside the encoding, at the price of each
    /// picture leaving one call late.
    ///
    /// Turning it off gives the picture still waiting, if there is one, so that none is
    /// lost; turning it on gives nothing.
    pub fn set_overlapped(&mut self, overlapped: bool) -> Result<Option<Encoded<'_>>> {
        self.overlapped = overlapped;
        if overlapped || !self.pending {
            return Ok(None);
        }
        if self.failed {
            return Err(self.error("the encoder failed earlier"));
        }
        let before = self.collect()?;
        Ok(self.encoded(before))
    }

    fn run(&mut self, picture: Input<'_>, ts: u64, key: bool) -> Result<Option<Encoded<'_>>> {
        if self.failed {
            return Err(self.error("the encoder failed earlier"));
        }
        // The one before has to be out of the way first: an encoder has one place for
        // results, and its picture may be in the memory about to be written over.
        let before = if self.pending { self.collect()? } else { None };
        if let Err(err) = self.backend.submit(picture, ts, key) {
            self.failed = true;
            return Err(self.error(err));
        }
        self.pending = true;
        let result = if self.overlapped {
            before
        } else {
            self.collect()?
        };
        Ok(self.encoded(result))
    }

    fn collect(&mut self) -> Result<Option<Meta>> {
        self.pending = false;
        self.backend.collect(&mut self.out).map_err(|err| {
            self.failed = true;
            Error::encoder(self.backend.hardware(), err)
        })
    }

    fn encoded(&self, meta: Option<Meta>) -> Option<Encoded<'_>> {
        meta.filter(|_| !self.out.is_empty()).map(|meta| Encoded {
            key: meta.key,
            ts: meta.ts,
            data: &self.out,
        })
    }

    fn error(&self, what: impl std::fmt::Display) -> Error {
        Error::encoder(self.backend.hardware(), what)
    }
}

/// Both sides even and at least 2, which is what 4:2:0 needs.
fn sized(width: usize, height: usize) -> Result<()> {
    if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(Error::encoder(
            false,
            "the picture has a size that cannot be encoded",
        ));
    }
    Ok(())
}

/// An encoder that only keeps count, for trying what surrounds one.
#[cfg(test)]
pub(crate) mod fake {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Default)]
    pub struct Log {
        /// The time of every picture handed over, and whether a key frame was asked for.
        pub submitted: Vec<(u64, bool)>,
        pub collected: usize,
        /// How many pictures were handed over while the one before was uncollected.
        pub piled_up: usize,
        pub bgra: usize,
    }

    pub struct Fake {
        pub log: Arc<Mutex<Log>>,
        pub hardware: bool,
        pub bgra: bool,
        /// The number of the picture (from 0) whose `submit` or `collect` fails.
        pub fail_submit: Option<usize>,
        pub fail_collect: Option<usize>,
        /// How long each picture takes to encode.
        pub takes: std::time::Duration,
        waiting: Option<(u64, bool, std::time::Instant)>,
        first: bool,
    }

    impl Fake {
        pub fn new(hardware: bool) -> (Self, Arc<Mutex<Log>>) {
            let log = Arc::new(Mutex::new(Log::default()));
            let fake = Self {
                log: log.clone(),
                hardware,
                bgra: false,
                fail_submit: None,
                fail_collect: None,
                takes: std::time::Duration::ZERO,
                waiting: None,
                first: true,
            };
            (fake, log)
        }
    }

    impl Backend for Fake {
        fn name(&self) -> &'static str {
            "a stand-in"
        }

        fn hardware(&self) -> bool {
            self.hardware
        }

        fn accepts_bgra(&self) -> bool {
            self.bgra
        }

        fn submit(&mut self, picture: Input<'_>, ts: u64, key: bool) -> anyhow::Result<()> {
            let mut log = self.log.lock().unwrap();
            if self.fail_submit == Some(log.submitted.len()) {
                anyhow::bail!("made to fail");
            }
            log.piled_up += self.waiting.is_some() as usize;
            log.bgra += matches!(picture, Input::Bgra(_)) as usize;
            log.submitted.push((ts, key));
            // The first picture is a key frame whether asked for or not.
            let key = std::mem::take(&mut self.first) || key;
            self.waiting = Some((ts, key, std::time::Instant::now()));
            Ok(())
        }

        fn collect(&mut self, out: &mut Vec<u8>) -> anyhow::Result<Option<Meta>> {
            let (ts, key, since) = self
                .waiting
                .take()
                .ok_or_else(|| anyhow::anyhow!("nothing was handed over"))?;
            let mut log = self.log.lock().unwrap();
            if self.fail_collect == Some(log.collected) {
                anyhow::bail!("made to fail");
            }
            log.collected += 1;
            drop(log);
            if let Some(left) = self.takes.checked_sub(since.elapsed()) {
                std::thread::sleep(left);
            }
            out.clear();
            out.extend_from_slice(&[0, 0, 0, 1, if key { 0x65 } else { 0x41 }]);
            out.extend_from_slice(&ts.to_le_bytes());
            Ok(Some(Meta { key, ts }))
        }
    }
}

#[cfg(all(test, feature = "codec"))]
#[path = "tests.rs"]
mod on_real_pictures;

#[cfg(test)]
mod tests {
    use super::{fake::Fake, *};

    fn planes(width: usize, height: usize) -> Planes {
        Planes::new(
            width,
            height,
            vec![0; width * height],
            vec![0; width * height / 4],
            vec![0; width * height / 4],
        )
        .unwrap()
    }

    #[test]
    fn bit_rates_stay_modest() {
        assert_eq!(bitrate_for(1920, 1080, 60), 6_000_000);
        assert!((9_000_000..9_500_000).contains(&bitrate_for(2560, 1440, 60)));
        assert!((3_000_000..3_500_000).contains(&bitrate_for(1280, 720, 60)));
        assert_eq!(bitrate_for(1920, 1080, 30), 3_900_000);
    }

    #[test]
    fn levels_allow_what_they_are_given() {
        assert_eq!(level_for(1280, 720, 30), 31);
        assert_eq!(level_for(1920, 1080, 30), 40);
        assert_eq!(level_for(1920, 1080, 60), 42);
        assert_eq!(level_for(2560, 1440, 60), 51);
        assert_eq!(level_for(3840, 2160, 30), 51);
        // What a card left to itself marks 5.1, which stops at 30 a second.
        assert_eq!(level_for(3840, 2160, 60), 52);
    }

    #[test]
    fn key_frames_are_told_by_their_units() {
        assert!(holds_key_frame(&[0, 0, 0, 1, 0x67, 9, 9, 0, 0, 1, 0x65, 1]));
        assert!(!holds_key_frame(&[0, 0, 0, 1, 0x41, 0x65, 0, 1, 0x65]));
        assert!(!holds_key_frame(&[]));
    }

    #[test]
    fn a_picture_of_another_size_is_refused() {
        let (fake, log) = Fake::new(true);
        let mut encoder = Encoder::over(Box::new(fake), 64, 36, None);
        assert!(encoder.encode(&planes(64, 38), 0, false).is_err());
        assert!(encoder.encode(&Planes::empty(), 0, false).is_err());
        let pixels = vec![0u8; 64 * 36 * 4];
        let frame = Frame::new(&pixels, 64, 36, 64 * 4).unwrap();
        assert!(matches!(
            encoder.encode_bgra(frame, 0, false),
            Err(Error::Encoder { hardware: true, .. })
        ));
        assert!(log.lock().unwrap().submitted.is_empty());
        assert!(Encoder::new(641, 360, 60, 1).is_err());
        assert!(Encoder::software(640, 0, 60, 1).is_err());
    }

    #[test]
    fn bgra_goes_to_an_encoder_that_takes_it_at_its_own_size_only() {
        let (mut fake, log) = Fake::new(true);
        fake.bgra = true;
        let mut encoder = Encoder::over(Box::new(fake), 64, 36, None);
        let pixels = vec![0u8; 80 * 40 * 4];
        // An odd row and column are left off.
        let frame = Frame::new(&pixels, 65, 37, 80 * 4).unwrap();
        assert!(encoder.encode_bgra(frame, 0, false).unwrap().is_some());
        let frame = Frame::new(&pixels, 66, 36, 80 * 4).unwrap();
        assert!(encoder.encode_bgra(frame, 1, false).is_err());
        assert_eq!(log.lock().unwrap().bgra, 1);
    }

    /// Overlapped, each call gives the picture before, with that picture's own time and
    /// kind; nothing is lost or reordered, not when it is turned off again either, and
    /// two pictures are never in the encoder at once.
    #[test]
    fn overlapped_pictures_come_one_call_late_and_none_is_lost() {
        let (fake, log) = Fake::new(true);
        let mut encoder = Encoder::over(Box::new(fake), 64, 36, None);
        let picture = planes(64, 36);
        let mut out = Vec::new();
        let mut take = |encoded: Option<Encoded<'_>>| {
            if let Some(encoded) = encoded {
                assert_eq!(encoded.data[5..], encoded.ts.to_le_bytes());
                out.push((encoded.ts, encoded.key));
            }
        };
        take(encoder.encode(&picture, 0, false).unwrap());
        take(encoder.encode(&picture, 1, false).unwrap());
        assert!(encoder.set_overlapped(true).unwrap().is_none());
        assert!(encoder.encode(&picture, 2, false).unwrap().is_none());
        take(encoder.encode(&picture, 3, true).unwrap());
        take(encoder.encode(&picture, 4, false).unwrap());
        take(encoder.set_overlapped(false).unwrap());
        assert!(encoder.set_overlapped(false).unwrap().is_none());
        take(encoder.encode(&picture, 5, false).unwrap());
        assert_eq!(
            out,
            [
                (0, true),
                (1, false),
                (2, false),
                (3, true),
                (4, false),
                (5, false)
            ]
        );
        let log = log.lock().unwrap();
        assert_eq!(
            (log.submitted.len(), log.collected, log.piled_up),
            (6, 6, 0)
        );
    }

    #[test]
    fn after_a_failure_the_encoder_is_not_used_again() {
        for collect in [false, true] {
            let (mut fake, log) = Fake::new(true);
            if collect {
                fake.fail_collect = Some(1);
            } else {
                fake.fail_submit = Some(1);
            }
            let mut encoder = Encoder::over(Box::new(fake), 64, 36, None);
            let picture = planes(64, 36);
            assert!(encoder.encode(&picture, 0, false).unwrap().is_some());
            assert!(matches!(
                encoder.encode(&picture, 1, false),
                Err(Error::Encoder { hardware: true, .. })
            ));
            let before = log.lock().unwrap().submitted.len();
            assert!(encoder.encode(&picture, 2, false).is_err());
            assert!(encoder.set_overlapped(true).unwrap().is_none());
            assert!(encoder.encode(&picture, 3, false).is_err());
            assert_eq!(
                log.lock().unwrap().submitted.len(),
                before,
                "nothing reached it after it failed"
            );
        }
    }

    #[test]
    fn says_what_it_is_and_why() {
        let (fake, _) = Fake::new(true);
        assert_eq!(
            Encoder::over(Box::new(fake), 64, 36, None).description(),
            "the graphics card (a stand-in)"
        );
        let (fake, _) = Fake::new(false);
        let encoder = Encoder::over(Box::new(fake), 64, 36, Some("NVIDIA: no such card".into()));
        assert_eq!(encoder.description(), "software (NVIDIA: no such card)");
        println!("encoding here is by {}", describe());
    }
}
