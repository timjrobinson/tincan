//! The real microphone and speakers, through cpal.
//!
//! Each direction has a thread of its own that opens its device, keeps it open
//! (`supervise`) and does the work that must not happen on the sound card's thread:
//!
//! - `tincan-speakers` asks for mixed sound, converts it to the card's rate and keeps a
//!   few milliseconds of it in a queue. The card's callback only empties that queue.
//! - `tincan-mic` takes what the card's callback queued, converts it to 48 kHz and
//!   encodes it. The callback only makes one channel of its several and fills the queue.
//!
//! So the callbacks never lock, allocate or wait; they wake their thread and return. The
//! microphone's queue is bounded: if the encoder falls behind, what waited is thrown away
//! rather than sent late.

use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    thread::{JoinHandle, Thread},
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    ErrorKind, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
};

use crate::{
    downmix::Downmix,
    ring::{ring, Consumer, Producer},
    session::{Backend, Choice, Errors, Mix, Packets, Sound},
    supervise::{supervise, Step, RETRY},
    Encoder, Resampler, FRAME, RATE, SPEAKING_HOLD, SPEAKING_LEVEL,
};

/// A microphone or an output the person can choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// What to put in `Choice` to get this device.
    pub id: String,
    pub name: String,
}

/// Everything sound can come from and go to on this computer.
#[derive(Debug, Clone, Default)]
pub struct DeviceList {
    pub inputs: Vec<DeviceInfo>,
    pub outputs: Vec<DeviceInfo>,
}

fn info(device: &cpal::Device) -> Option<DeviceInfo> {
    let id = device.id().ok()?.to_string();
    let name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| id.clone());
    Some(DeviceInfo { id, name })
}

/// Lists the devices to choose from. Empty where the system will not say.
pub fn devices() -> DeviceList {
    let host = cpal::default_host();
    let list = |devices: Option<Vec<cpal::Device>>| -> Vec<DeviceInfo> {
        let mut out: Vec<DeviceInfo> = Vec::new();
        for found in devices.unwrap_or_default().iter().filter_map(info) {
            // A sound server offers every output as an input too, to record what is playing.
            if !found.id.ends_with(".monitor") && !out.iter().any(|d| d.id == found.id) {
                out.push(found);
            }
        }
        out
    };
    DeviceList {
        inputs: list(host.input_devices().ok().map(Iterator::collect)),
        outputs: list(host.output_devices().ok().map(Iterator::collect)),
    }
}

/// The chosen device if it is still there, otherwise the default one.
fn pick(want: Option<&str>, input: bool) -> Option<cpal::Device> {
    let host = cpal::default_host();
    let chosen = want.and_then(|want| {
        let is = |d: &cpal::Device| d.id().is_ok_and(|id| id.to_string() == want);
        if input {
            host.input_devices().ok()?.find(is)
        } else {
            host.output_devices().ok()?.find(is)
        }
    });
    chosen.or_else(|| {
        if input {
            host.default_input_device()
        } else {
            host.default_output_device()
        }
    })
}

/// The stream settings the device suggests, with a short buffer where it would otherwise be
/// long: a sound server's own default is a second or two, far too much for a conversation.
fn low_latency(device: &cpal::Device, supported: cpal::SupportedStreamConfig) -> StreamConfig {
    let mut config: StreamConfig = supported.into();
    if device
        .id()
        .is_ok_and(|id| id.to_string().starts_with("pulseaudio:"))
    {
        // 10 ms. Played sound is buffered twice that.
        config.buffer_size = cpal::BufferSize::Fixed(config.sample_rate / 100);
    }
    config
}

/// How much sound is kept ready for the speakers beyond what the card last asked for.
/// It is delay added to everything heard, and the margin for this thread being late.
const CUSHION: Duration = Duration::from_millis(15);
/// More than this waiting to be encoded, beyond one delivery from the card, means the
/// encoder fell behind: it is dropped, not sent late.
const BACKLOG: Duration = Duration::from_millis(200);
/// Samples handled at a time on a sound card's thread, from the stack.
const CHUNK: usize = 256;

/// What the two threads and the callbacks share with the `Engine`.
struct Controls {
    stop: AtomicBool,
    muted: AtomicBool,
    /// Set to have what waits to be encoded, or to be played, thrown away.
    flush_in: AtomicBool,
    flush_out: AtomicBool,
    started: Instant,
    /// Milliseconds after `started` at which the microphone last picked up speech, plus one.
    last_loud: AtomicU64,
}

/// A running voice session: capturing, encoding and playing until dropped.
pub struct Engine {
    controls: Arc<Controls>,
    threads: Vec<JoinHandle<()>>,
}

impl Engine {
    /// Opens the chosen microphone and speakers (the default ones for a choice that is not
    /// there any more), each on its own thread, so that a microphone that takes a second
    /// or two to wake does not hold up hearing the others. `mix` is asked for what to
    /// play; `on_packet` gets each Opus packet to send. A missing device is reported
    /// through `on_error` and tried again every few seconds while the other direction
    /// carries on, so someone without a microphone can still listen. A device unplugged
    /// mid-call is reported once and replaced by the default one.
    pub fn start(
        choice: Choice,
        muted: bool,
        mut mix: Mix,
        mut on_packet: Packets,
        on_error: Errors,
    ) -> Result<Self> {
        let controls = Arc::new(Controls {
            stop: AtomicBool::new(false),
            muted: AtomicBool::new(muted),
            flush_in: AtomicBool::new(false),
            flush_out: AtomicBool::new(false),
            started: Instant::now(),
            last_loud: AtomicU64::new(0),
        });
        let mut encoder = Encoder::new()?;
        // From here on dropping `engine` stops whatever was started.
        let mut engine = Self {
            controls: controls.clone(),
            threads: Vec::new(),
        };

        let (ctl, errors, want) = (controls.clone(), on_error.clone(), choice.output);
        let speakers = std::thread::Builder::new().name("tincan-speakers".into());
        engine.threads.push(speakers.spawn(move || {
            supervise(
                &ctl.stop,
                "Speakers",
                RETRY,
                &*errors,
                || Output::open(want.as_deref(), ctl.clone(), errors.clone()),
                |output| output.work(&mut mix),
            )
        })?);

        let (ctl, errors, want) = (controls, on_error, choice.input);
        let mic = std::thread::Builder::new().name("tincan-mic".into());
        engine.threads.push(mic.spawn(move || {
            let mut samples = Vec::with_capacity(FRAME * 4);
            supervise(
                &ctl.stop,
                "Microphone",
                RETRY,
                &*errors,
                || Input::open(want.as_deref(), errors.clone()),
                |input| input.work(&ctl, &mut encoder, &mut samples, &mut on_packet),
            )
        })?);
        Ok(engine)
    }

    fn wake(&self) {
        for thread in &self.threads {
            thread.thread().unpark();
        }
    }

    /// Whether the microphone has picked up speech in the last moment.
    pub fn speaking(&self) -> bool {
        let at = self.controls.last_loud.load(Ordering::Relaxed);
        at != 0 && self.controls.started.elapsed() < Duration::from_millis(at - 1) + SPEAKING_HOLD
    }

    /// While muted the microphone stays open (waking it takes a while) but nothing is
    /// encoded, and nothing recorded while muted is sent after.
    pub fn set_muted(&self, muted: bool) {
        self.controls.muted.store(muted, Ordering::Relaxed);
        self.controls.flush_in.store(true, Ordering::Relaxed);
        self.wake();
    }

    /// Throws away what is waiting to be encoded and what is waiting to be played.
    pub fn flush(&self) {
        self.controls.flush_in.store(true, Ordering::Relaxed);
        self.controls.flush_out.store(true, Ordering::Relaxed);
        self.wake();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.controls.stop.store(true, Ordering::Relaxed);
        self.wake();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Sound for Engine {
    fn speaking(&self) -> bool {
        Engine::speaking(self)
    }
    fn set_muted(&self, muted: bool) {
        Engine::set_muted(self, muted)
    }
    fn flush(&self) {
        Engine::flush(self)
    }
}

/// The computer's own sound devices, for a `Session`.
pub struct Devices;

impl Backend for Devices {
    type Sound = Engine;

    fn open(
        &mut self,
        choice: &Choice,
        muted: bool,
        mix: Mix,
        on_packet: Packets,
        on_error: Errors,
    ) -> Result<Engine> {
        Engine::start(choice.clone(), muted, mix, on_packet, on_error)
    }
}

/// What cpal reports while a stream runs. Most of it is not an error: a buffer that ran
/// dry, a refused priority, the default device changing under a stream that follows it.
/// A device that is gone sets `lost` and wakes the thread that will reopen it; anything
/// else is shown once per stream.
fn watch(
    what: &'static str,
    on_error: &Errors,
    lost: &Arc<AtomicBool>,
    worker: &Thread,
) -> impl FnMut(cpal::Error) + Send + 'static {
    let (on_error, lost, worker) = (on_error.clone(), lost.clone(), worker.clone());
    let mut reported = false;
    move |err| match err.kind() {
        ErrorKind::Xrun
        | ErrorKind::RealtimeDenied
        | ErrorKind::DeviceChanged
        | ErrorKind::DeviceBusy => {}
        ErrorKind::DeviceNotAvailable
        | ErrorKind::HostUnavailable
        | ErrorKind::StreamInvalidated => {
            lost.store(true, Ordering::Relaxed);
            worker.unpark();
        }
        _ => {
            if !reported {
                reported = true;
                on_error(format!("{what} problem: {err}"));
            }
        }
    }
}

/// An open microphone, on the thread that encodes what it records.
struct Input {
    _stream: Stream,
    queue: Consumer,
    resampler: Resampler,
    rate: u32,
    lost: Arc<AtomicBool>,
    /// The card had more than the queue would take.
    overrun: Arc<AtomicBool>,
    /// The most frames the card delivered at once.
    largest: Arc<AtomicUsize>,
}

impl Input {
    fn open(want: Option<&str>, on_error: Errors) -> Result<Self> {
        let device = pick(want, true).context("no microphone found")?;
        let supported = device.default_input_config()?;
        let format = supported.sample_format();
        let config = low_latency(&device, supported);
        let channels = config.channels.max(1) as usize;
        let rate = config.sample_rate.max(1);

        // Two seconds: far more than is ever allowed to wait, so that a card delivering
        // in large pieces still fits.
        let (queue_in, queue) = ring(rate as usize * 2);
        let lost = Arc::new(AtomicBool::new(false));
        let overrun = Arc::new(AtomicBool::new(false));
        let largest = Arc::new(AtomicUsize::new(0));
        let worker = std::thread::current();

        fn build<T>(
            device: &cpal::Device,
            config: StreamConfig,
            channels: usize,
            mut queue: Producer,
            (overrun, largest, worker): (Arc<AtomicBool>, Arc<AtomicUsize>, Thread),
            on_error: impl FnMut(cpal::Error) + Send + 'static,
        ) -> Result<Stream>
        where
            T: SizedSample + Send + 'static,
            f32: FromSample<T>,
        {
            let mut downmix = Downmix::new(channels);
            Ok(device.build_input_stream(
                config,
                move |data: &[T], _: &cpal::InputCallbackInfo| {
                    let mut chunk = [0.0f32; CHUNK];
                    let mut filled = 0;
                    let mut fitted = true;
                    for frame in data.chunks(channels) {
                        chunk[filled] = downmix.frame(frame.iter().map(|s| f32::from_sample(*s)));
                        filled += 1;
                        if filled == CHUNK {
                            fitted &= queue.push(&chunk) == CHUNK;
                            filled = 0;
                        }
                    }
                    fitted &= queue.push(&chunk[..filled]) == filled;
                    if !fitted {
                        overrun.store(true, Ordering::Relaxed);
                    }
                    largest.fetch_max(data.len() / channels, Ordering::Relaxed);
                    worker.unpark();
                },
                on_error,
                None,
            )?)
        }
        let errors = watch("Microphone", &on_error, &lost, &worker);
        let shared = (overrun.clone(), largest.clone(), worker);
        let stream = match format {
            SampleFormat::F32 => build::<f32>(&device, config, channels, queue_in, shared, errors),
            SampleFormat::I16 => build::<i16>(&device, config, channels, queue_in, shared, errors),
            SampleFormat::U16 => build::<u16>(&device, config, channels, queue_in, shared, errors),
            SampleFormat::I32 => build::<i32>(&device, config, channels, queue_in, shared, errors),
            other => Err(anyhow!("unsupported microphone sample format {other}")),
        }?;
        stream.play()?;
        Ok(Self {
            _stream: stream,
            queue,
            resampler: Resampler::new(rate, RATE),
            rate,
            lost,
            overrun,
            largest,
        })
    }

    /// Encodes what has been recorded since the last turn, then waits for more.
    fn work(
        &mut self,
        ctl: &Controls,
        encoder: &mut Encoder,
        samples: &mut Vec<f32>,
        on_packet: &mut Packets,
    ) -> Step {
        if self.lost.load(Ordering::Relaxed) {
            return Step::Lost;
        }
        let muted = ctl.muted.load(Ordering::Relaxed);
        let allowed = (self.rate as f32 * BACKLOG.as_secs_f32()) as usize
            + self.largest.load(Ordering::Relaxed);
        let stale = self.queue.len() > allowed;
        if muted
            || stale
            || self.overrun.swap(false, Ordering::Relaxed)
            || ctl.flush_in.swap(false, Ordering::Relaxed)
        {
            // Nothing from before this moment may end up in a packet after it.
            self.queue.clear();
            self.resampler = Resampler::new(self.rate, RATE);
            encoder.reset();
        }
        if muted {
            std::thread::park_timeout(Duration::from_millis(50));
            return Step::Continue;
        }
        let mut chunk = [0.0f32; FRAME];
        loop {
            let n = self.queue.pop(&mut chunk);
            if n == 0 {
                break;
            }
            samples.clear();
            self.resampler.process(&chunk[..n], samples);
            let encoded = encoder.push(samples, |packet, level| {
                if level >= SPEAKING_LEVEL {
                    let at = ctl.started.elapsed().as_millis() as u64 + 1;
                    ctl.last_loud.store(at, Ordering::Relaxed);
                }
                on_packet(packet);
            });
            if encoded.is_err() {
                // One bad frame; start the encoder clean rather than give up the call.
                encoder.reset();
            }
        }
        std::thread::park_timeout(Duration::from_millis(10));
        Step::Continue
    }
}

/// Open speakers, on the thread that keeps them fed.
struct Output {
    _stream: Stream,
    queue: Producer,
    resampler: Resampler,
    /// Samples at the card's rate to keep ready beyond one request.
    cushion: usize,
    /// The most frames the card asked for at once lately.
    wanted: Arc<AtomicUsize>,
    lost: Arc<AtomicBool>,
    /// Mixed sound at 48 kHz, half a frame at a time, and the same at the card's rate.
    block: Vec<f32>,
    converted: Vec<f32>,
}

impl Output {
    fn open(want: Option<&str>, ctl: Arc<Controls>, on_error: Errors) -> Result<Self> {
        let device = pick(want, false).context("no speakers found")?;
        let supported = device.default_output_config()?;
        let format = supported.sample_format();
        let config = low_latency(&device, supported);
        let channels = config.channels.max(1) as usize;
        let rate = config.sample_rate.max(1);

        let (queue, queue_out) = ring(rate as usize * 2);
        let lost = Arc::new(AtomicBool::new(false));
        let wanted = Arc::new(AtomicUsize::new(0));
        let worker = std::thread::current();

        fn build<T>(
            device: &cpal::Device,
            config: StreamConfig,
            channels: usize,
            mut queue: Consumer,
            (ctl, wanted, worker): (Arc<Controls>, Arc<AtomicUsize>, Thread),
            on_error: impl FnMut(cpal::Error) + Send + 'static,
        ) -> Result<Stream>
        where
            T: SizedSample + FromSample<f32> + Send + 'static,
        {
            Ok(device.build_output_stream(
                config,
                move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                    // The largest recent request. It eases back down, so that one large
                    // request when the stream starts does not add delay for the whole call.
                    let before = wanted.load(Ordering::Relaxed);
                    wanted.store(
                        (data.len() / channels).max(before - before / 64),
                        Ordering::Relaxed,
                    );
                    if ctl.flush_out.swap(false, Ordering::Relaxed) {
                        queue.clear();
                    }
                    let mut chunk = [0.0f32; CHUNK];
                    for part in data.chunks_mut(CHUNK * channels) {
                        let frames = part.len().div_ceil(channels);
                        // Whatever is not ready in time is silence.
                        let ready = queue.pop(&mut chunk[..frames]);
                        chunk[ready..frames].fill(0.0);
                        for (frame, sample) in part.chunks_mut(channels).zip(&chunk) {
                            frame.fill(T::from_sample(*sample));
                        }
                    }
                    worker.unpark();
                },
                on_error,
                None,
            )?)
        }
        let errors = watch("Speaker", &on_error, &lost, &worker);
        let shared = (ctl, wanted.clone(), worker);
        let stream = match format {
            SampleFormat::F32 => build::<f32>(&device, config, channels, queue_out, shared, errors),
            SampleFormat::I16 => build::<i16>(&device, config, channels, queue_out, shared, errors),
            SampleFormat::U16 => build::<u16>(&device, config, channels, queue_out, shared, errors),
            SampleFormat::I32 => build::<i32>(&device, config, channels, queue_out, shared, errors),
            other => Err(anyhow!("unsupported speaker sample format {other}")),
        }?;
        stream.play()?;
        Ok(Self {
            _stream: stream,
            queue,
            resampler: Resampler::new(RATE, rate),
            cushion: (rate as f32 * CUSHION.as_secs_f32()) as usize,
            wanted,
            lost,
            block: vec![0.0; FRAME / 2],
            converted: Vec::with_capacity(rate as usize / 50),
        })
    }

    /// Tops the queue up to one request and the cushion, then waits to be woken by the
    /// card taking some.
    fn work(&mut self, mix: &mut Mix) -> Step {
        if self.lost.load(Ordering::Relaxed) {
            return Step::Lost;
        }
        let want =
            (self.cushion + self.wanted.load(Ordering::Relaxed)).min(self.queue.capacity() / 2);
        while self.queue.len() < want {
            mix(&mut self.block);
            self.converted.clear();
            self.resampler.process(&self.block, &mut self.converted);
            self.queue.push(&self.converted);
        }
        std::thread::park_timeout(Duration::from_millis(10));
        Step::Continue
    }
}
