//! The thread that shows a screen: read, scale, encode, hand over, at a steady pace
//! (`pace`), and only while someone is watching.
//!
//! What it does when things go wrong, by the kind of error (`crate::Error`):
//! - the screen cannot be opened or read: it is opened again, by the same name, and at
//!   the `MAX_FAILURES`th failure without a good second in between the stream gives up
//!   and says why. It is never swapped for another screen;
//! - the graphics card's encoder fails: the stream goes on in software, once, at the
//!   size software keeps up with;
//! - anything else, a panic included: the stream gives up and says so.
//!
//! The loop only knows the screen and the encoder through `Rig`, so all of this is tried
//! with stand-ins for both.

mod pace;

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use self::pace::{Keys, Pacer};
use crate::{
    capture::{self, Screen},
    convert::{fit, Converter},
    encode::{self, Encoder},
    error::{Error, Result},
};

/// The screen failing to open or read this many times in a row ends the stream.
const MAX_FAILURES: u32 = 5;
/// How long to leave a screen that failed before opening it again.
const RETRY_AFTER: Duration = Duration::from_millis(400);
/// How many lines are sent, at most, when the caller leaves it open: the screen as it
/// is where the graphics card encodes, which costs the processor little at any size;
/// otherwise what software keeps up with.
const LINES_ON_CARD: u32 = 2160;
const LINES_IN_SOFTWARE: u32 = 1440;

#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// The screen, as `Source::id`.
    pub source: String,
    /// Pictures are scaled down to this height if the screen is taller. Nothing leaves
    /// it to the stream, which goes by what ends up encoding.
    pub max_height: Option<u32>,
    pub fps: u32,
}

struct Shared {
    stop: AtomicBool,
    viewers: AtomicUsize,
    key: AtomicU64,
    /// What is encoding right now, in words: nothing while nobody watches.
    encoding: Mutex<Option<String>>,
}

/// A screen being shown. Dropping it stops, and waits for the thread to have stopped.
pub struct Stream {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    /// `frame` is called on the stream's own thread with each encoded picture: whether it
    /// is a key frame, when it was taken in microseconds since the start, and its bytes.
    /// `failed` is called once, on that thread, if the stream has to give up; after it
    /// `frame` is not called again. Fails if the thread cannot be started.
    pub fn start(
        options: Options,
        frame: impl FnMut(bool, u64, &[u8]) + Send + 'static,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Result<Self> {
        Self::start_on(Real, options, frame, failed)
    }

    fn start_on(
        mut rig: impl Rig + Send + 'static,
        options: Options,
        mut frame: impl FnMut(bool, u64, &[u8]) + Send + 'static,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Result<Self> {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            viewers: AtomicUsize::new(0),
            key: AtomicU64::new(0),
            encoding: Mutex::new(None),
        });
        let thread = {
            let shared = shared.clone();
            thread::Builder::new()
                .name("tincan-screen".into())
                .spawn(move || {
                    // A panic anywhere below (a driver's library, a bug here) would
                    // otherwise end the thread without a word, and the stream would go
                    // on being announced with nothing behind it.
                    let outcome = catch_unwind(AssertUnwindSafe(|| {
                        run(&mut rig, &options, &shared, &mut frame)
                    }));
                    *lock(&shared.encoding) = None;
                    match outcome {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => failed(err.to_string()),
                        Err(panic) => {
                            let why = panic
                                .downcast_ref::<&str>()
                                .map(|s| s.to_string())
                                .or_else(|| panic.downcast_ref::<String>().cloned())
                                .unwrap_or_default();
                            failed(format!("showing the screen stopped unexpectedly: {why}"));
                        }
                    }
                })
                .map_err(|err| {
                    Error::unsupported(format!("could not start showing the screen: {err}"))
                })?
        };
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// How many are watching. With nobody, the screen is not read at all.
    pub fn set_viewers(&self, viewers: usize) {
        self.shared.viewers.store(viewers, Ordering::Relaxed);
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }

    /// Asks for a key frame: `count` only has to differ from the last one given.
    pub fn set_key(&self, count: u64) {
        self.shared.key.store(count, Ordering::Relaxed);
    }

    /// What is encoding the stream right now, in words, and if the graphics card was
    /// passed over or gave up, why. Nothing while nobody is watching.
    pub fn encoding(&self) -> Option<String> {
        lock(&self.shared.encoding).clone()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where the loop gets its screen and its encoder.
trait Rig {
    fn screen(&mut self, source: &str) -> Result<Box<dyn Screen>>;
    /// The best encoder there is for this stream, or with `software` one that leaves the
    /// graphics card alone.
    fn encoder(
        &mut self,
        width: usize,
        height: usize,
        fps: u32,
        threads: usize,
        software: bool,
    ) -> Result<Encoder>;
    /// Whether an encoder asked for without `software` is expected to be the card's.
    fn hardware(&mut self) -> bool;
}

struct Real;

impl Rig for Real {
    fn screen(&mut self, source: &str) -> Result<Box<dyn Screen>> {
        capture::open(source)
    }

    fn encoder(
        &mut self,
        width: usize,
        height: usize,
        fps: u32,
        threads: usize,
        software: bool,
    ) -> Result<Encoder> {
        if software {
            Encoder::software(width, height, fps, threads)
        } else {
            Encoder::new(width, height, fps, threads)
        }
    }

    fn hardware(&mut self) -> bool {
        encode::hardware()
    }
}

/// Waits until `deadline`, or until the stream is told to stop: whichever is first.
fn wait_until(deadline: Instant, shared: &Shared) {
    while !shared.stop.load(Ordering::Relaxed) {
        let Some(left) = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
        else {
            return;
        };
        thread::park_timeout(left);
    }
}

fn run(
    rig: &mut dyn Rig,
    options: &Options,
    shared: &Shared,
    frame: &mut dyn FnMut(bool, u64, &[u8]),
) -> Result<()> {
    let fps = options.fps.clamp(5, 60);
    let every = Duration::from_secs(1) / fps;
    // Enough threads to keep up, few enough to leave the game its processor.
    let cores = thread::available_parallelism().map_or(2, |n| n.get());
    let threads = (cores / 2).clamp(1, 4);
    let mut converter = Converter::new(threads);
    let mut screen: Option<Box<dyn Screen>> = None;
    let mut encoder: Option<(Encoder, (usize, usize))> = None;
    let started = Instant::now();
    let mut pacer = Pacer::new(every, started);
    let mut keys = Keys::new(shared.key.load(Ordering::Relaxed));
    // Failures since things last went well for a second, and pictures since the last.
    let mut failures = 0;
    let mut good = 0;
    // Why the graphics card's encoder is no longer used for this stream, once it failed.
    let mut card_failed: Option<String> = None;
    // Whether the pictures are being sized for the software encoder: because the card
    // failed, or because it would not take this stream when last asked.
    let mut software = false;
    let mut overlapped = false;

    while !shared.stop.load(Ordering::Relaxed) {
        if shared.viewers.load(Ordering::Relaxed) == 0 {
            // Nobody to send to: let go of the screen, and of the encoder, which may be
            // holding a picture nobody will want, and wait to be told otherwise. A card
            // that would not take the stream is asked again for the next viewer; one
            // that failed is not.
            screen = None;
            encoder = None;
            overlapped = false;
            software = card_failed.is_some();
            *lock(&shared.encoding) = None;
            keys.want();
            thread::park_timeout(Duration::from_millis(500));
            pacer.restart(Instant::now());
            continue;
        }
        keys.asked(shared.key.load(Ordering::Relaxed));

        let mut encoding = Duration::ZERO;
        let result = (|| -> Result<()> {
            if screen.is_none() {
                screen = Some(rig.screen(&options.source)?);
            }
            let picture = screen.as_mut().expect("just opened").frame()?;
            let at = started.elapsed();
            // How large it is sent goes by what will encode it, unless the caller said.
            let lines_for = |software: bool| match software {
                true => options.max_height.unwrap_or(LINES_IN_SOFTWARE) as usize,
                false => options.max_height.unwrap_or(LINES_ON_CARD) as usize,
            };
            if !software && options.max_height.is_none() && !rig.hardware() {
                software = true;
            }
            let mut lines = lines_for(software);
            let mut size = fit(picture.width(), picture.height(), lines);
            if encoder
                .as_ref()
                .is_none_or(|(_, made_for)| *made_for != size)
            {
                encoder = None;
                let mut made = rig.encoder(size.0, size.1, fps, threads, card_failed.is_some())?;
                let mut what = made.description();
                if !made.is_hardware() && !software {
                    // There is no card, or it would not take this stream: software from
                    // here on, at software's size if the size was chosen for the card.
                    software = true;
                    lines = lines_for(true);
                    if fit(picture.width(), picture.height(), lines) != size {
                        size = fit(picture.width(), picture.height(), lines);
                        made = rig.encoder(size.0, size.1, fps, threads, true)?;
                    }
                }
                if let Some(why) = &card_failed {
                    what = format!("software (the graphics card's encoder failed: {why})");
                }
                *lock(&shared.encoding) = Some(what);
                encoder = Some((made, size));
                keys.want();
                pacer.forgive();
                overlapped = false;
            }
            let (encoder, _) = encoder.as_mut().expect("just made");
            let key = keys.take(Instant::now());
            let ts = at.as_micros() as u64;
            let began = Instant::now();
            if pacer.behind() && !overlapped && encoder.is_hardware() {
                // The card takes long enough over each picture that waiting for it is
                // what makes the stream late: from here its work overlaps the reading
                // of the next screen.
                overlapped = true;
                encoder.set_overlapped(true)?;
                if let Some(what) = lock(&shared.encoding).as_mut() {
                    what.push_str(", a picture behind to keep up");
                }
            }
            // A screen sent at its own size goes to the graphics card as it is, if there
            // is one encoding that takes it; otherwise it is converted, and scaled, here.
            let whole = size == (picture.width() & !1, picture.height() & !1);
            let encoded = if whole && encoder.takes_bgra() {
                encoder.encode_bgra(picture, ts, key)?
            } else {
                let planes = converter.convert(&picture, lines)?;
                encoder.encode(planes, ts, key)?
            };
            encoding = began.elapsed();
            if let Some(encoded) = encoded {
                if encoded.key {
                    keys.made();
                }
                frame(encoded.key, encoded.ts, encoded.data);
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                good += 1;
                if good >= fps {
                    failures = 0;
                }
            }
            Err(Error::Unsupported(why)) => return Err(Error::Unsupported(why)),
            Err(Error::Encoder {
                hardware: true,
                message,
            }) if card_failed.is_none() => {
                // Once: the next encoder is made without the card, and if that fails
                // too it counts like any other failure.
                card_failed = Some(message);
                software = true;
                encoder = None;
            }
            Err(err) => {
                // The screen may have changed shape, or gone: start over on it. An
                // encoder that failed is of no more use either.
                failures += 1;
                good = 0;
                if failures >= MAX_FAILURES {
                    return Err(err);
                }
                screen = None;
                encoder = None;
                wait_until(Instant::now() + RETRY_AFTER, shared);
            }
        }

        if let Some(due) = pacer.done(Instant::now(), encoding) {
            wait_until(due, shared);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::{
        encode::fake::{Fake, Log},
        picture::Frame,
    };

    /// What the stand-ins saw and what they are to do, shared with the test.
    #[derive(Default)]
    struct Plan {
        size: (usize, usize),
        /// How many times the screen was opened, and read.
        opened: usize,
        read: usize,
        /// Reads that fail: the next this many, then it works again.
        fail_reads: usize,
        /// Opening fails with this from now on.
        gone: Option<Error>,
        panic_on_read: bool,
        /// Every encoder asked for: its size and whether software was asked for.
        encoders: Vec<(usize, usize, bool)>,
        /// Whether there is a card, and at which picture (of each of its encoders) it fails.
        card: bool,
        card_refuses: bool,
        card_fails_at: Option<usize>,
        software_fails_at: Option<usize>,
        card_takes: Duration,
        logs: Vec<Arc<Mutex<Log>>>,
    }

    #[derive(Clone)]
    struct Staged(Arc<Mutex<Plan>>);

    struct Canvas(Arc<Mutex<Plan>>, Vec<u8>, (usize, usize));

    impl Screen for Canvas {
        fn frame(&mut self) -> Result<Frame<'_>> {
            let mut plan = self.0.lock().unwrap();
            plan.read += 1;
            if plan.panic_on_read {
                panic!("the screen blew up");
            }
            if plan.fail_reads > 0 {
                plan.fail_reads -= 1;
                return Err(Error::capture("the screens were rearranged"));
            }
            let (w, h) = self.2;
            Frame::new(&self.1, w, h, w * 4)
        }
    }

    impl Rig for Staged {
        fn screen(&mut self, _source: &str) -> Result<Box<dyn Screen>> {
            let mut plan = self.0.lock().unwrap();
            plan.opened += 1;
            if let Some(err) = &plan.gone {
                return Err(err.clone());
            }
            let (w, h) = plan.size;
            Ok(Box::new(Canvas(
                self.0.clone(),
                vec![0x55; w * h * 4],
                (w, h),
            )))
        }

        fn encoder(
            &mut self,
            width: usize,
            height: usize,
            fps: u32,
            _threads: usize,
            software: bool,
        ) -> Result<Encoder> {
            assert_eq!(fps, 60);
            let mut plan = self.0.lock().unwrap();
            plan.encoders.push((width, height, software));
            let on_card = plan.card && !software && !plan.card_refuses;
            let (mut fake, log) = Fake::new(on_card);
            fake.bgra = on_card;
            fake.fail_collect = if on_card {
                plan.card_fails_at
            } else {
                plan.software_fails_at
            };
            fake.takes = if on_card {
                plan.card_takes
            } else {
                Duration::ZERO
            };
            plan.logs.push(log);
            let why = (plan.card_refuses && !software).then(|| "the card is busy".to_string());
            Ok(Encoder::over(Box::new(fake), width, height, why))
        }

        fn hardware(&mut self) -> bool {
            self.0.lock().unwrap().card
        }
    }

    struct Show {
        plan: Arc<Mutex<Plan>>,
        stream: Stream,
        /// Each picture that came out: whether a key frame, and its time.
        frames: mpsc::Receiver<(bool, u64)>,
        failed: mpsc::Receiver<String>,
    }

    fn show(plan: Plan, max_height: Option<u32>) -> Show {
        let plan = Arc::new(Mutex::new(plan));
        let (sender, frames) = mpsc::channel();
        let (gave_up, failed) = mpsc::channel();
        let stream = Stream::start_on(
            Staged(plan.clone()),
            Options {
                source: "x11:DP-1".into(),
                max_height,
                fps: 60,
            },
            move |key, ts, data| {
                assert_eq!(&data[..4], &[0, 0, 0, 1]);
                let _ = sender.send((key, ts));
            },
            move |why| {
                let _ = gave_up.send(why);
            },
        )
        .unwrap();
        Show {
            plan,
            stream,
            frames,
            failed,
        }
    }

    fn small() -> Plan {
        Plan {
            size: (64, 36),
            ..Default::default()
        }
    }

    const SOON: Duration = Duration::from_secs(5);

    impl Show {
        fn frames(&self, count: usize) -> Vec<(bool, u64)> {
            (0..count)
                .map(|_| self.frames.recv_timeout(SOON).expect("a picture"))
                .collect()
        }

        fn still_going(&self) {
            assert!(self.failed.try_recv().is_err(), "the stream gave up");
        }
    }

    #[test]
    fn nothing_is_read_until_someone_watches_and_the_first_picture_is_a_key_frame() {
        let show = show(small(), Some(1080));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(show.plan.lock().unwrap().opened, 0);
        assert_eq!(show.stream.encoding(), None);
        show.stream.set_viewers(1);
        let frames = show.frames(10);
        assert!(frames[0].0, "the first picture is a key frame");
        assert!(frames[1..].iter().all(|(key, _)| !key), "and the only one");
        assert!(
            frames.windows(2).all(|pair| pair[0].1 < pair[1].1),
            "in order"
        );
        // About 60 a second: ten pictures take a sixth of a second, give or take.
        let took = frames[9].1 - frames[0].1;
        assert!(
            (100_000..400_000).contains(&took),
            "ten pictures took {took} µs"
        );
        assert_eq!(show.stream.encoding().as_deref(), Some("software"));

        // Nobody watching: the screen is let go of, and the next viewer starts with a
        // key frame from a new encoder.
        show.stream.set_viewers(0);
        thread::sleep(Duration::from_millis(100));
        while show.frames.try_recv().is_ok() {}
        let read = show.plan.lock().unwrap().read;
        thread::sleep(Duration::from_millis(100));
        assert_eq!(show.plan.lock().unwrap().read, read);
        assert_eq!(show.stream.encoding(), None);
        show.stream.set_viewers(2);
        assert!(show.frames(1)[0].0);
        let plan = show.plan.lock().unwrap();
        assert_eq!((plan.opened, plan.encoders.len()), (2, 2));
        drop(plan);
        show.still_going();
    }

    #[test]
    fn a_screen_at_its_own_size_goes_to_the_card_as_it_is() {
        let show = show(
            Plan {
                card: true,
                ..small()
            },
            None,
        );
        show.stream.set_viewers(1);
        show.frames(5);
        let plan = show.plan.lock().unwrap();
        assert_eq!(plan.encoders, [(64, 36, false)]);
        let log = plan.logs[0].lock().unwrap();
        assert_eq!(log.bgra, log.submitted.len());
        drop(log);
        drop(plan);
        assert_eq!(
            show.stream.encoding().as_deref(),
            Some("the graphics card (a stand-in)")
        );
        // Scaled down, it is converted here first.
        let scaled = self::show(
            Plan {
                card: true,
                ..small()
            },
            Some(18),
        );
        scaled.stream.set_viewers(1);
        scaled.frames(5);
        let plan = scaled.plan.lock().unwrap();
        assert_eq!(plan.encoders, [(32, 18, false)]);
        assert_eq!(plan.logs[0].lock().unwrap().bgra, 0);
    }

    #[test]
    fn a_card_that_fails_mid_stream_is_replaced_by_software_once() {
        let show = show(
            Plan {
                card: true,
                card_fails_at: Some(3),
                ..small()
            },
            Some(1080),
        );
        show.stream.set_viewers(1);
        let frames = show.frames(12);
        // Three from the card, then the rest from software, starting with a key frame.
        assert_eq!(frames.iter().filter(|(key, _)| *key).count(), 2);
        assert!(frames[3].0);
        let plan = show.plan.lock().unwrap();
        assert_eq!(plan.encoders, [(64, 36, false), (64, 36, true)]);
        assert_eq!(plan.opened, 1, "the screen was not to blame");
        drop(plan);
        let what = show.stream.encoding().unwrap();
        assert!(
            what.starts_with("software (the graphics card's encoder failed: made to fail"),
            "{what}"
        );
        show.still_going();
    }

    #[test]
    fn software_failing_as_well_ends_the_stream() {
        let show = show(
            Plan {
                card: true,
                card_fails_at: Some(2),
                software_fails_at: Some(1),
                ..small()
            },
            Some(1080),
        );
        show.stream.set_viewers(1);
        let why = show.failed.recv_timeout(SOON).expect("the stream gives up");
        assert_eq!(why, "made to fail");
        let plan = show.plan.lock().unwrap();
        assert_eq!(plan.encoders[0], (64, 36, false));
        assert!(
            plan.encoders[1..].iter().all(|e| *e == (64, 36, true)),
            "the card is not gone back to"
        );
        assert_eq!(plan.encoders.len(), 1 + MAX_FAILURES as usize);
    }

    #[test]
    fn left_open_the_size_goes_by_what_encodes() {
        // Taller than software is given, on a card that then fails.
        let size = (480, 2880);
        let show = show(
            Plan {
                size,
                card: true,
                card_fails_at: Some(2),
                ..Default::default()
            },
            None,
        );
        show.stream.set_viewers(1);
        show.frames(4);
        assert_eq!(
            show.plan.lock().unwrap().encoders,
            [(360, 2160, false), (240, 1440, true)]
        );
        drop(show);
        // A card that will not take this stream: software, at software's size, and it
        // says why.
        let show = self::show(
            Plan {
                size,
                card: true,
                card_refuses: true,
                ..Default::default()
            },
            None,
        );
        show.stream.set_viewers(1);
        show.frames(3);
        assert_eq!(
            show.plan.lock().unwrap().encoders,
            [(360, 2160, false), (240, 1440, true)]
        );
        assert_eq!(
            show.stream.encoding().as_deref(),
            Some("software (the card is busy)")
        );
        drop(show);
        // No card at all, and what the caller asks for is kept to either way.
        let show = self::show(
            Plan {
                size,
                ..Default::default()
            },
            None,
        );
        show.stream.set_viewers(1);
        show.frames(2);
        assert_eq!(show.plan.lock().unwrap().encoders, [(240, 1440, false)]);
        drop(show);
        let show = self::show(
            Plan {
                size,
                card: true,
                ..Default::default()
            },
            Some(720),
        );
        show.stream.set_viewers(1);
        show.frames(2);
        assert_eq!(show.plan.lock().unwrap().encoders, [(120, 720, false)]);
    }

    #[test]
    fn a_screen_that_fails_is_opened_again_and_one_that_stays_gone_ends_the_stream() {
        let show = show(
            Plan {
                fail_reads: 3,
                ..small()
            },
            Some(1080),
        );
        show.stream.set_viewers(1);
        // Long enough for the failures to be forgotten.
        assert!(show.frames(70)[0].0);
        assert_eq!(show.plan.lock().unwrap().opened, 4);
        show.still_going();
        // Gone for good: the stream says so, and never opens anything else.
        show.plan.lock().unwrap().gone =
            Some(Error::capture("the screen being shown is no longer there"));
        show.plan.lock().unwrap().fail_reads = 1;
        let why = show.failed.recv_timeout(SOON).expect("the stream gives up");
        assert_eq!(why, "the screen being shown is no longer there");
        assert_eq!(
            show.plan.lock().unwrap().opened,
            4 + MAX_FAILURES as usize - 1
        );
        // Nothing comes after it gave up.
        while show.frames.try_recv().is_ok() {}
        thread::sleep(Duration::from_millis(100));
        assert!(show.frames.try_recv().is_err());
    }

    #[test]
    fn something_this_system_cannot_do_ends_the_stream_at_once() {
        let show = show(
            Plan {
                gone: Some(Error::unsupported("not built for this system")),
                ..small()
            },
            Some(1080),
        );
        show.stream.set_viewers(1);
        assert_eq!(
            show.failed.recv_timeout(SOON).unwrap(),
            "not built for this system"
        );
        assert_eq!(show.plan.lock().unwrap().opened, 1);
    }

    #[test]
    fn a_panic_on_the_thread_is_reported_not_swallowed() {
        let show = show(
            Plan {
                panic_on_read: true,
                ..small()
            },
            Some(1080),
        );
        show.stream.set_viewers(1);
        let why = show
            .failed
            .recv_timeout(SOON)
            .expect("the stream says it stopped");
        assert_eq!(
            why,
            "showing the screen stopped unexpectedly: the screen blew up"
        );
        // And stopping it afterwards is still fine.
        drop(show.stream);
    }

    #[test]
    fn a_card_too_slow_to_wait_for_has_its_work_overlapped() {
        // Longer than a sixtieth of a second over every picture.
        let show = show(
            Plan {
                card: true,
                card_takes: Duration::from_millis(19),
                ..small()
            },
            Some(1080),
        );
        show.stream.set_viewers(1);
        let frames = show.frames(60);
        show.still_going();
        let what = show.stream.encoding().unwrap();
        assert_eq!(
            what,
            "the graphics card (a stand-in), a picture behind to keep up"
        );
        // Every picture handed over came out, in order, none twice.
        assert!(frames.windows(2).all(|pair| pair[0].1 < pair[1].1));
        let plan = show.plan.lock().unwrap();
        assert_eq!(plan.encoders.len(), 1);
        let log = plan.logs[0].lock().unwrap();
        assert_eq!(log.piled_up, 0);
        assert!(log.submitted.len() - log.collected <= 1);
        // The same card, quick: left alone.
        drop(log);
        drop(plan);
        let quick = self::show(
            Plan {
                card: true,
                ..small()
            },
            Some(1080),
        );
        quick.stream.set_viewers(1);
        quick.frames(40);
        assert_eq!(
            quick.stream.encoding().as_deref(),
            Some("the graphics card (a stand-in)")
        );
    }

    #[test]
    fn stopping_does_not_wait_out_a_pause() {
        // In the wait between two tries at a screen that fails.
        let show = show(
            Plan {
                fail_reads: 1000,
                ..small()
            },
            Some(1080),
        );
        show.stream.set_viewers(1);
        thread::sleep(Duration::from_millis(50));
        let began = Instant::now();
        drop(show.stream);
        assert!(
            began.elapsed() < Duration::from_millis(200),
            "took {:?}",
            began.elapsed()
        );
        // And while idle.
        let show = self::show(small(), Some(1080));
        thread::sleep(Duration::from_millis(50));
        let began = Instant::now();
        drop(show.stream);
        assert!(
            began.elapsed() < Duration::from_millis(200),
            "took {:?}",
            began.elapsed()
        );
    }
}
