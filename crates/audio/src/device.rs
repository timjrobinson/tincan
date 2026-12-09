//! Microphone in, speakers out.

use std::{
    collections::VecDeque,
    hash::Hash,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
};

use crate::{Encoder, Mixer, Resampler, FRAME, RATE, SPEAKING_HOLD, SPEAKING_LEVEL};

/// A running voice session: capturing, encoding and playing until dropped.
pub struct Engine {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    started: Instant,
    /// Milliseconds after `started` at which the microphone last picked up speech, plus one.
    last_loud: Arc<AtomicU64>,
}

impl Engine {
    /// Opens the default microphone and speakers. `on_packet` gets each Opus packet to send;
    /// `mixer` is what gets played. A missing device is reported through `on_error` and the
    /// other direction carries on, so someone without a microphone can still listen.
    pub fn start<K>(
        mixer: Arc<Mutex<Mixer<K>>>,
        on_packet: impl FnMut(&[u8]) + Send + 'static,
        on_error: impl Fn(String) + Send + Sync + 'static,
    ) -> Self
    where
        K: Eq + Hash + Copy + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let last_loud = Arc::new(AtomicU64::new(0));
        let started = Instant::now();
        let thread = {
            let (stop, last_loud) = (stop.clone(), last_loud.clone());
            // Streams are not `Send` everywhere, so they live and die on this thread.
            std::thread::Builder::new()
                .name("tincan-audio".into())
                .spawn(move || {
                    let on_error = Arc::new(on_error);
                    let input = capture(on_packet, started, last_loud, on_error.clone())
                        .map_err(|e| on_error(format!("Microphone unavailable: {e:#}")))
                        .ok();
                    let output = playback(mixer, on_error.clone())
                        .map_err(|e| on_error(format!("Speakers unavailable: {e:#}")))
                        .ok();
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    drop((input, output));
                })
                .ok()
        };
        Self {
            stop,
            thread,
            started,
            last_loud,
        }
    }

    /// Whether the microphone has picked up speech in the last moment.
    pub fn speaking(&self) -> bool {
        let at = self.last_loud.load(Ordering::Relaxed);
        at != 0
            && self.started.elapsed() < Duration::from_millis(at - 1) + SPEAKING_HOLD
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

type OnError = Arc<dyn Fn(String) + Send + Sync>;

fn report(on_error: &OnError, what: &'static str) -> impl FnMut(cpal::Error) + Send + 'static {
    let on_error = on_error.clone();
    let mut reported = false;
    move |err| {
        // Glitches come in bursts; one notice is enough.
        if !reported {
            reported = true;
            on_error(format!("{what} problem: {err}"));
        }
    }
}

fn capture(
    mut on_packet: impl FnMut(&[u8]) + Send + 'static,
    started: Instant,
    last_loud: Arc<AtomicU64>,
    on_error: OnError,
) -> Result<Stream> {
    let device = cpal::default_host()
        .default_input_device()
        .context("no microphone found")?;
    let supported = device.default_input_config()?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let channels = config.channels.max(1) as usize;

    // Encoding happens off the sound card's thread, which must never be kept waiting.
    let (tx, rx) = mpsc::channel::<Vec<f32>>();
    let rate = config.sample_rate;
    let mut encoder = Encoder::new()?;
    std::thread::Builder::new()
        .name("tincan-encode".into())
        .spawn(move || {
            let mut resampler = Resampler::new(rate, RATE);
            let mut buf = Vec::with_capacity(FRAME * 4);
            while let Ok(mono) = rx.recv() {
                buf.clear();
                resampler.process(&mono, &mut buf);
                let res = encoder.push(&buf, |packet, level| {
                    if level >= SPEAKING_LEVEL {
                        let at = started.elapsed().as_millis() as u64 + 1;
                        last_loud.store(at, Ordering::Relaxed);
                    }
                    on_packet(packet);
                });
                if res.is_err() {
                    break;
                }
            }
        })?;

    fn build<T>(
        device: &cpal::Device,
        config: StreamConfig,
        channels: usize,
        tx: mpsc::Sender<Vec<f32>>,
        on_error: &OnError,
    ) -> Result<Stream>
    where
        T: SizedSample + Send + 'static,
        f32: FromSample<T>,
    {
        Ok(device.build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mono = data
                    .chunks(channels)
                    .map(|frame| {
                        frame.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / frame.len() as f32
                    })
                    .collect();
                let _ = tx.send(mono);
            },
            report(on_error, "Microphone"),
            None,
        )?)
    }
    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, config, channels, tx, &on_error),
        SampleFormat::I16 => build::<i16>(&device, config, channels, tx, &on_error),
        SampleFormat::U16 => build::<u16>(&device, config, channels, tx, &on_error),
        SampleFormat::I32 => build::<i32>(&device, config, channels, tx, &on_error),
        other => Err(anyhow!("unsupported microphone sample format {other}")),
    }?;
    stream.play()?;
    Ok(stream)
}

fn playback<K>(mixer: Arc<Mutex<Mixer<K>>>, on_error: OnError) -> Result<Stream>
where
    K: Eq + Hash + Copy + Send + 'static,
{
    let device = cpal::default_host()
        .default_output_device()
        .context("no speakers found")?;
    let supported = device.default_output_config()?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let channels = config.channels.max(1) as usize;

    // Pulls mixed audio at 48 kHz in half-frame steps and hands it out at the card's rate.
    let mut resampler = Resampler::new(RATE, config.sample_rate);
    let mut ready: VecDeque<f32> = VecDeque::new();
    let mut block = vec![0.0f32; FRAME / 2];
    let next = move |frames: usize| -> VecDeque<f32> {
        while ready.len() < frames {
            mixer.lock().unwrap_or_else(|e| e.into_inner()).mix(&mut block);
            resampler.process(&block, &mut ready);
        }
        let rest = ready.split_off(frames);
        std::mem::replace(&mut ready, rest)
    };

    fn build<T>(
        device: &cpal::Device,
        config: StreamConfig,
        channels: usize,
        mut next: impl FnMut(usize) -> VecDeque<f32> + Send + 'static,
        on_error: &OnError,
    ) -> Result<Stream>
    where
        T: SizedSample + FromSample<f32> + Send + 'static,
    {
        Ok(device.build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let mono = next(data.len() / channels);
                for (frame, sample) in data.chunks_mut(channels).zip(mono) {
                    frame.fill(T::from_sample(sample));
                }
            },
            report(on_error, "Speaker"),
            None,
        )?)
    }
    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, config, channels, next, &on_error),
        SampleFormat::I16 => build::<i16>(&device, config, channels, next, &on_error),
        SampleFormat::U16 => build::<u16>(&device, config, channels, next, &on_error),
        SampleFormat::I32 => build::<i32>(&device, config, channels, next, &on_error),
        other => Err(anyhow!("unsupported speaker sample format {other}")),
    }?;
    stream.play()?;
    Ok(stream)
}
