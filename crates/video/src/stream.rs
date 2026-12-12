//! The thread that shows a screen: read, scale, encode, hand over, at a steady pace, and
//! only while someone is watching.

use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    codec::Encoder,
    convert::{fit, Converter},
    Capturer,
};

/// A key frame is not made more often than this, however many ask.
const KEY_GAP: Duration = Duration::from_millis(1500);
/// Late this many frames more than on time, the encoder is told to overlap its work with
/// the reading of the screen (`Encoder::set_overlapped`), for as long as it lasts.
const LATE_ENOUGH: u32 = 20;
/// The screen failing to open or read this many times in a row ends the stream.
const MAX_FAILURES: u32 = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// The screen, as `Source::id`.
    pub source: String,
    /// Pictures are scaled down to this height if the screen is taller.
    pub max_height: u32,
    pub fps: u32,
}

struct Shared {
    stop: AtomicBool,
    viewers: AtomicUsize,
    key: AtomicU64,
}

/// A screen being shown. Dropping it stops.
pub struct Stream {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    /// `frame` is called on the stream's own thread with each encoded picture: whether it
    /// is a key frame, when it was taken in microseconds since the start, and its bytes.
    /// `failed` is called once if the stream has to give up.
    pub fn start(
        options: Options,
        mut frame: impl FnMut(bool, u64, &[u8]) + Send + 'static,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            viewers: AtomicUsize::new(0),
            key: AtomicU64::new(0),
        });
        let thread = {
            let shared = shared.clone();
            thread::Builder::new()
                .name("tincan-screen".into())
                .spawn(move || {
                    if let Err(err) = run(&options, &shared, &mut frame) {
                        failed(format!("{err:#}"));
                    }
                })
                .ok()
        };
        Self { shared, thread }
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

fn run(options: &Options, shared: &Shared, frame: &mut dyn FnMut(bool, u64, &[u8])) -> anyhow::Result<()> {
    let fps = options.fps.clamp(5, 60);
    let every = Duration::from_secs(1) / fps;
    // Enough threads to keep up, few enough to leave the game its processor.
    let cores = thread::available_parallelism().map_or(2, |n| n.get());
    let threads = (cores / 2).clamp(1, 4);
    let mut converter = Converter::new(threads);
    let mut capturer: Option<Capturer> = None;
    let mut encoder: Option<(Encoder, (usize, usize))> = None;
    let started = Instant::now();
    let mut due = Instant::now();
    let mut key_seen = shared.key.load(Ordering::Relaxed);
    let mut key_wanted = true;
    let mut last_key: Option<Instant> = None;
    let mut failures = 0;
    let mut late = 0u32;

    while !shared.stop.load(Ordering::Relaxed) {
        if shared.viewers.load(Ordering::Relaxed) == 0 {
            // Nobody to send to: let go of the screen, and of the encoder, which may be
            // holding a picture nobody will want, and wait to be told otherwise.
            capturer = None;
            encoder = None;
            late = 0;
            key_wanted = true;
            thread::park_timeout(Duration::from_millis(500));
            due = Instant::now();
            continue;
        }
        let asked = shared.key.load(Ordering::Relaxed);
        if asked != key_seen {
            key_seen = asked;
            key_wanted = true;
        }

        let result = (|| -> anyhow::Result<()> {
            if capturer.is_none() {
                capturer = Some(Capturer::open(&options.source)?);
            }
            let screen = capturer.as_mut().expect("just opened").frame()?;
            let at = started.elapsed();
            let size = fit(screen.width, screen.height, options.max_height as usize);
            if encoder.as_ref().is_none_or(|(_, made_for)| *made_for != size) {
                encoder = Some((Encoder::new(size.0, size.1, fps, threads)?, size));
                key_wanted = true;
                late = 0;
            }
            let key = key_wanted && last_key.is_none_or(|at| at.elapsed() >= KEY_GAP);
            if key {
                // Counted from the asking: the key frame itself may come out a call later.
                last_key = Some(Instant::now());
            }
            let (encoder, _) = encoder.as_mut().expect("just made");
            if late >= LATE_ENOUGH {
                encoder.set_overlapped(true);
            }
            let ts = at.as_micros() as u64;
            // A screen sent at its own size goes to the graphics card as it is, if there
            // is one encoding; otherwise it is converted, and scaled, here.
            let whole = size == (screen.width & !1, screen.height & !1);
            let encoded = if whole && encoder.is_hardware() {
                encoder.encode_bgra(screen.data, screen.stride, ts, key)?
            } else {
                let planes =
                    converter.convert(screen.data, screen.stride, screen.width, screen.height, options.max_height as usize);
                encoder.encode(planes, ts, key)?
            };
            if let Some(encoded) = encoded {
                if encoded.key {
                    key_wanted = false;
                }
                frame(encoded.key, encoded.ts, encoded.data);
            }
            Ok(())
        })();
        match result {
            Ok(()) => failures = 0,
            Err(err) => {
                // The screen may have changed shape, or gone: start over on it.
                failures += 1;
                if failures >= MAX_FAILURES {
                    return Err(err);
                }
                capturer = None;
                encoder = None;
                thread::sleep(Duration::from_millis(400));
            }
        }

        due += every;
        let now = Instant::now();
        match due.checked_duration_since(now) {
            Some(wait) => {
                if late < LATE_ENOUGH {
                    late = late.saturating_sub(1);
                }
                thread::sleep(wait);
            }
            // Late. A little is made up for by starting the next at once; more than a
            // frame's worth is not: those frames are lost.
            None => {
                late = (late + 1).min(LATE_ENOUGH);
                if now.duration_since(due) > every {
                    due = now;
                }
            }
        }
    }
    Ok(())
}
