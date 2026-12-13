//! Proof that an encoder does what it says. The encoders reached through VA-API and AMF
//! were written without a card to run them on, and what they talk to differs from driver
//! to driver, so each is made to encode a few moving pictures in every way the stream
//! will use it, and our own decoder has to get the same pictures back, before it is
//! given a real one.
//!
//! A hang or a panic counts as failing. A driver that takes the whole program down
//! cannot be caught, so a note is left on disk before the check and removed after it
//! (`keep_verdicts`): a note found there means the last try never came back, and the
//! encoder is not tried again until the program is updated. NVENC, which has run and
//! is not put through the check, is still opened for the first time between such notes
//! (`noted`): a driver can take the program down there as well.
//!
//! What this cannot catch: anything that only shows at full size or after minutes, and
//! how fast the card is.

// Without a card to check, or without `codec` to check with, parts of this are unused.
#![cfg_attr(not(all(feature = "card", feature = "codec")), allow(dead_code))]

use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

use anyhow::{bail, Result};

use super::{Backend, Encoder};
use crate::picture::Planes;

/// The size of the pictures tried: small, and not a whole number of blocks high, so that
/// what is cut off the bottom is tried as well.
pub const SIZE: (usize, usize) = (640, 360);
const STEP: u64 = 16_667;
/// How many pictures, which one asks for a key frame, from which on results are
/// collected a picture late, and from which on they are collected at once again.
const PICTURES: usize = 14;
const KEY_AT: usize = 4;
const OVERLAP_FROM: usize = 7;
const OVERLAP_UNTIL: usize = 12;
/// How far a decoded picture may be from the one sent, on average, in levels of 255.
/// Wrong planes, sizes or headers come out many times this.
const CLOSE: f64 = 10.0;

/// How long an encoder gets to show what it can do.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

/// Where the notes are kept, and what tells one version of the program from the next.
pub(crate) type Notes = (PathBuf, String);
static NOTES: OnceLock<Notes> = OnceLock::new();
const NOTES_FILE: &str = "encoder-check";

/// What a note found means for the encoder it names.
pub(crate) const LEFT_ALONE: &str =
    "it took the program down when last tried, and is left alone until an update";

/// Has the checks of the graphics card's encoders leave their notes in `dir` (the
/// program's own data folder), so that one that took the program down is not tried at
/// every start. `version` is the program's: a new one tries again. To be called once,
/// before the first stream; without it every start tries afresh.
pub fn keep_verdicts(dir: impl Into<PathBuf>, version: &str) {
    let _ = NOTES.set((dir.into(), version.replace(['\n', '\r'], " ")));
}

/// Runs `check` between leaving a note under `name` and removing it, and gives what it
/// gave. If the note is already there the check is not run, and `LEFT_ALONE` is the
/// answer: the last time, it never returned.
pub(crate) fn noted<T>(name: &str, check: impl FnOnce() -> T) -> std::result::Result<T, String> {
    noted_in(NOTES.get(), name, check)
}

/// `noted`, with the notes kept where `notes` says: nowhere, if it says nothing.
pub(crate) fn noted_in<T>(
    notes: Option<&Notes>,
    name: &str,
    check: impl FnOnce() -> T,
) -> std::result::Result<T, String> {
    // One check at a time, so that two cannot rewrite the file between them.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Some((dir, version)) = notes else {
        return Ok(check());
    };
    let path = dir.join(NOTES_FILE);
    let line = format!("{version} {name}");
    let notes = fs::read_to_string(&path).unwrap_or_default();
    if notes.lines().any(|note| note == line) {
        return Err(LEFT_ALONE.into());
    }
    let left = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut file| {
            writeln!(file, "{line}")?;
            file.sync_all()
        })
        .is_ok();
    let verdict = check();
    if left {
        // Notes of other versions go too: they are of no more use.
        let kept: String = fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter(|note| *note != line && note.starts_with(&format!("{version} ")))
            .map(|note| format!("{note}\n"))
            .collect();
        let _ = if kept.is_empty() {
            fs::remove_file(&path)
        } else {
            fs::write(&path, kept)
        };
    }
    Ok(verdict)
}

/// Makes an encoder with `make` and says what is wrong with it, if anything. On a thread
/// of its own, so that code never run before can hang or panic without taking the
/// program with it: either counts as a failure. `name` tells this encoder from others
/// in the notes.
pub fn problem(
    name: &str,
    make: impl FnOnce(usize, usize, u32) -> Result<Box<dyn Backend>> + Send + 'static,
) -> Option<String> {
    noted(name, || {
        let (answer, result) = std::sync::mpsc::channel();
        let started = std::thread::Builder::new()
            .name("tincan-encoder-check".into())
            .spawn(move || {
                let tried = make(SIZE.0, SIZE.1, 60)
                    .and_then(|backend| proves(&mut Encoder::over(backend, SIZE.0, SIZE.1, None)));
                let _ = answer.send(tried.err().map(|err| format!("{err:#}")));
            });
        if started.is_err() {
            return Some("the encoder could not be checked".into());
        }
        result
            .recv_timeout(PATIENCE)
            .unwrap_or_else(|_| Some("the encoder did not get through its check".into()))
    })
    .unwrap_or_else(Some)
}

/// Something that moves over something that does not.
fn picture(step: usize) -> Planes {
    let (w, h) = SIZE;
    let (mut y, mut u, mut v) = (vec![0; w * h], vec![0; w * h / 4], vec![0; w * h / 4]);
    for (i, y) in y.iter_mut().enumerate() {
        let (x, row) = (i % w, i / w);
        let inside = (x + w - step * 6) % w < 80 && (60..140).contains(&row);
        *y = if inside {
            210
        } else {
            40 + (x / 8) as u8 + (row / 4) as u8
        };
    }
    for (i, (u, v)) in u.iter_mut().zip(&mut v).enumerate() {
        let (x, row) = (i % (w / 2), i / (w / 2));
        *u = 90 + (x / 8) as u8;
        *v = 110 + (row / 4) as u8;
    }
    Planes::new(w, h, y, u, v).expect("a picture of the size it says")
}

/// What is wrong with the encoder, if anything.
#[cfg(feature = "codec")]
pub(crate) fn proves(encoder: &mut Encoder) -> Result<()> {
    use openh264::{decoder::Decoder, formats::YUVSource};

    use super::Encoded;

    let (w, h) = SIZE;
    let pictures: Vec<Planes> = (0..PICTURES).map(picture).collect();
    let mut decoder = Decoder::new()?;
    let mut shown = 0;
    let mut next = 0;
    // Every picture comes out, in order, with the time and kind it went in with, and
    // decodes to what was sent.
    let mut take = |encoded: Encoded<'_>| -> Result<()> {
        if encoded.ts != next as u64 * STEP {
            bail!("picture {next} came out as {}", encoded.ts / STEP);
        }
        if encoded.key != (next == 0 || next == KEY_AT) {
            bail!(
                "picture {next} is {}a key frame",
                if encoded.key { "" } else { "not " }
            );
        }
        if !encoded.data.starts_with(&[0, 0, 0, 1]) && !encoded.data.starts_with(&[0, 0, 1]) {
            bail!("picture {next} is not in the form expected");
        }
        let wanted = &pictures[next];
        next += 1;
        let Some(decoded) = decoder.decode(encoded.data)? else {
            return Ok(());
        };
        if decoded.dimensions() != (w, h) {
            bail!("pictures come out {:?}", decoded.dimensions());
        }
        let off = |plane: &[u8], stride: usize, sent: &[u8], width: usize| {
            let mut error = 0u64;
            for (row, sent) in plane.chunks(stride).zip(sent.chunks(width)) {
                for (a, b) in row[..width].iter().zip(sent) {
                    error += (*a as i64 - *b as i64).unsigned_abs();
                }
            }
            error as f64 / sent.len() as f64
        };
        let (ys, us, vs) = decoded.strides();
        let worst = off(decoded.y(), ys, wanted.y(), w)
            .max(off(decoded.u(), us, wanted.u(), w / 2))
            .max(off(decoded.v(), vs, wanted.v(), w / 2));
        if worst > CLOSE {
            bail!("picture {} comes out wrong by {worst:.0}", next - 1);
        }
        shown += 1;
        Ok(())
    };
    for (index, sent) in pictures.iter().enumerate() {
        if index == OVERLAP_FROM {
            encoder.set_overlapped(true)?;
        }
        if index == OVERLAP_UNTIL {
            // The one still waiting comes out now.
            match encoder.set_overlapped(false)? {
                Some(encoded) => take(encoded)?,
                None => bail!("picture {} was lost", index - 1),
            }
        }
        match encoder.encode(sent, index as u64 * STEP, index == KEY_AT)? {
            Some(encoded) => take(encoded)?,
            None if index == OVERLAP_FROM => {}
            None => bail!("picture {index} was left out"),
        }
    }
    if next != PICTURES {
        bail!("only {next} of {PICTURES} pictures came out");
    }
    if shown < PICTURES - 4 {
        bail!("only {shown} of {PICTURES} pictures could be decoded");
    }
    Ok(())
}

/// Without a decoder to check with (a build that is only type-checked), nothing passes.
#[cfg(not(feature = "codec"))]
pub(crate) fn proves(encoder: &mut Encoder) -> Result<()> {
    for index in 0..PICTURES {
        encoder.encode(&picture(index), index as u64 * STEP, index == KEY_AT)?;
    }
    bail!("nothing to check the encoder with")
}

#[cfg(all(test, feature = "codec"))]
mod tests {
    use super::*;
    use crate::encode::{Input, Meta};

    /// An encoder as the check sees one, with something done to each picture first.
    struct Spoilt(Box<dyn Backend>, fn(&Planes) -> Planes);

    impl Backend for Spoilt {
        fn name(&self) -> &'static str {
            self.0.name()
        }

        fn submit(&mut self, picture: Input<'_>, ts: u64, key: bool) -> Result<()> {
            let Input::Planes(picture) = picture else {
                bail!("the check sends planes");
            };
            self.0.submit(Input::Planes(&(self.1)(picture)), ts, key)
        }

        fn collect(&mut self, out: &mut Vec<u8>) -> Result<Option<Meta>> {
            self.0.collect(out)
        }
    }

    fn software() -> Box<dyn Backend> {
        Box::new(crate::encode::software::Software::new(SIZE.0, SIZE.1, 60, 2).unwrap())
    }

    fn with(spoil: fn(&Planes) -> Planes) -> Encoder {
        // A card that is there but busy (out of memory, say) is not what is being tested.
        let card = crate::encode::select::card().map(|card| card.open(SIZE.0, SIZE.1, 60));
        let backend = match card {
            Some(Ok(backend)) => backend,
            Some(Err(err)) => {
                eprintln!("the card was passed over: {err:#}");
                software()
            }
            None => software(),
        };
        Encoder::over(Box::new(Spoilt(backend, spoil)), SIZE.0, SIZE.1, None)
    }

    fn copy(picture: &Planes) -> Planes {
        Planes::new(
            picture.width(),
            picture.height(),
            picture.y().to_vec(),
            picture.u().to_vec(),
            picture.v().to_vec(),
        )
        .unwrap()
    }

    /// The check that an untried card's encoder has to pass lets through the encoders
    /// known to work, and stops ones that get the picture wrong.
    #[test]
    fn the_check_tells_a_good_encoder_from_a_bad_one() {
        let (w, h) = SIZE;
        proves(&mut with(copy)).unwrap();
        proves(&mut Encoder::software(w, h, 60, 1).unwrap()).unwrap();
        proves(&mut Encoder::over(software(), w, h, None)).unwrap();
        let swapped: fn(&Planes) -> Planes = |p| {
            Planes::new(
                p.width(),
                p.height(),
                p.y().to_vec(),
                p.v().to_vec(),
                p.u().to_vec(),
            )
            .unwrap()
        };
        let shifted: fn(&Planes) -> Planes = |p| {
            let mut y = p.y().to_vec();
            y.rotate_left(p.width() * 40 + 24);
            Planes::new(p.width(), p.height(), y, p.u().to_vec(), p.v().to_vec()).unwrap()
        };
        let frozen: fn(&Planes) -> Planes = |p| {
            Planes::new(
                p.width(),
                p.height(),
                vec![p.y()[0]; p.y().len()],
                p.u().to_vec(),
                p.v().to_vec(),
            )
            .unwrap()
        };
        for (what, spoil) in [
            ("colours swapped", swapped),
            ("moved", shifted),
            ("blank", frozen),
        ] {
            let outcome = proves(&mut with(spoil));
            println!("{what}: {outcome:?}");
            assert!(outcome.is_err(), "a picture {what} got through");
        }
    }

    /// An encoder that loses the picture waiting when overlap is turned off, or reports
    /// the wrong kind of picture, does not pass.
    #[test]
    fn the_check_stops_an_encoder_that_miscounts() {
        struct Miscounts(Box<dyn Backend>, usize, u8);
        impl Backend for Miscounts {
            fn name(&self) -> &'static str {
                "one that miscounts"
            }
            fn submit(&mut self, picture: Input<'_>, ts: u64, key: bool) -> Result<()> {
                self.0.submit(picture, ts, key)
            }
            fn collect(&mut self, out: &mut Vec<u8>) -> Result<Option<Meta>> {
                self.1 += 1;
                let meta = self.0.collect(out)?;
                Ok(match self.2 {
                    // Says nothing came of the eleventh picture.
                    0 if self.1 == 11 => None,
                    // Calls the third a key frame.
                    1 if self.1 == 3 => meta.map(|m| Meta { key: true, ..m }),
                    // Stamps the sixth with another time.
                    2 if self.1 == 6 => meta.map(|m| Meta { ts: m.ts + 1, ..m }),
                    _ => meta,
                })
            }
        }
        for fault in 0..3 {
            let mut encoder = Encoder::over(
                Box::new(Miscounts(software(), 0, fault)),
                SIZE.0,
                SIZE.1,
                None,
            );
            let outcome = proves(&mut encoder);
            println!("fault {fault}: {outcome:?}");
            assert!(outcome.is_err());
        }
    }

    #[test]
    fn a_check_that_hangs_or_panics_fails() {
        assert!(problem("panics", |_, _, _| panic!("on purpose")).is_some());
        assert!(problem("fails", |_, _, _| bail!("no such thing"))
            .is_some_and(|why| why == "no such thing"));
        assert!(problem("works", |w, h, fps| Ok(
            Box::new(crate::encode::software::Software::new(w, h, fps, 1)?) as Box<dyn Backend>
        ))
        .is_none());
    }

    /// A note left by a check that never returned keeps that encoder from being tried
    /// again, until the version changes. (The notes are given a folder of this test's
    /// own: the program's one place for them is never set in a test run, so that the
    /// encoders the other tests try leave nothing anywhere.)
    #[test]
    fn an_encoder_that_took_the_program_down_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("tincan-video-notes-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let notes = (dir.clone(), "1.0".to_string());
        let path = dir.join(NOTES_FILE);
        // While a check runs its note is there; afterwards it is gone.
        let seen = noted_in(Some(&notes), "good", || {
            assert_eq!(fs::read_to_string(&path).unwrap(), "1.0 good\n");
            7
        });
        assert_eq!(seen, Ok(7));
        assert!(!path.exists());
        // A check that never came back left its note behind, among others.
        fs::write(&path, "0.9 good\n1.0 bad\n").unwrap();
        let mut ran = false;
        assert_eq!(
            noted_in(Some(&notes), "bad", || ran = true),
            Err(LEFT_ALONE.into())
        );
        assert!(!ran);
        // Another encoder is still tried, and tidies away the notes of older versions.
        assert_eq!(
            noted_in(Some(&notes), "good", || Some("broken")),
            Ok(Some("broken"))
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "1.0 bad\n");
        // With nowhere to keep notes every check runs, and nothing is written.
        assert_eq!(noted_in(None, "bad", || 1), Ok(1));
        assert_eq!(fs::read_to_string(&path).unwrap(), "1.0 bad\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
