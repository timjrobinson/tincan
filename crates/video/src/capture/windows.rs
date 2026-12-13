//! Windows: the screen through the Graphics Capture API (the `windows-capture` crate, which
//! hands over each new picture on a thread of its own). **Written without a Windows
//! machine to run it on: only type-checked.**
//!
//! Windows only sends a picture when the screen has changed. So once one has arrived,
//! `frame` never waits: it gives the newest, or the one before again, and the stream
//! keeps its own pace. A screen is found by its device name (`\\.\DISPLAY1`), which
//! stays with it when others are unplugged, not by its place in the list.

use std::{
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use anyhow::{anyhow, bail};
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    frame::Frame as CapturedFrame,
    graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl},
    monitor::Monitor,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
};

use super::{pick, Source};
use crate::{
    error::{Error, Result},
    picture::Frame,
};

/// How long the first picture may take to arrive.
const FIRST_PICTURE: Duration = Duration::from_secs(3);

type HandlerError = Box<dyn std::error::Error + Send + Sync>;

pub fn supported() -> bool {
    true
}

/// A screen by its device name, which is its own for as long as it is plugged in.
pub(crate) fn source_id(monitor: &Monitor) -> Option<String> {
    Some(format!("win:{}", monitor.device_name().ok()?))
}

pub fn sources() -> Vec<Source> {
    let primary = Monitor::primary().ok();
    Monitor::enumerate()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|monitor| {
            Some(Source {
                id: source_id(&monitor)?,
                name: monitor
                    .name()
                    .ok()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| "Screen".into()),
                width: monitor.width().ok()?,
                height: monitor.height().ok()?,
                primary: primary == Some(monitor),
            })
        })
        .collect()
}

/// The newest picture, left by the capture thread for ours to pick up.
#[derive(Default)]
struct Latest {
    data: Vec<u8>,
    width: usize,
    height: usize,
    stride: usize,
    /// Goes up with every picture.
    count: u64,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    latest: Mutex<Latest>,
    fresh: Condvar,
}

struct Handler(Arc<Shared>);

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Arc<Shared>;
    type Error = HandlerError;

    fn new(ctx: Context<Self::Flags>) -> std::result::Result<Self, Self::Error> {
        Ok(Self(ctx.flags))
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut CapturedFrame,
        _control: InternalCaptureControl,
    ) -> std::result::Result<(), Self::Error> {
        let mut buffer = frame.buffer().map_err(|err| err.to_string())?;
        let (width, height, stride) = (
            buffer.width() as usize,
            buffer.height() as usize,
            buffer.row_pitch() as usize,
        );
        let pixels = buffer.as_raw_buffer();
        let mut latest = self.0.latest.lock().unwrap_or_else(|e| e.into_inner());
        latest.data.clear();
        latest.data.extend_from_slice(pixels);
        latest.width = width;
        latest.height = height;
        latest.stride = stride;
        latest.count += 1;
        self.0.fresh.notify_all();
        Ok(())
    }

    fn on_closed(&mut self) -> std::result::Result<(), Self::Error> {
        self.0
            .latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
        self.0.fresh.notify_all();
        Ok(())
    }
}

pub struct Capturer {
    shared: Arc<Shared>,
    control: Option<CaptureControl<Handler, HandlerError>>,
    /// The picture last handed out, and which one it was.
    current: Vec<u8>,
    size: (usize, usize, usize),
    seen: u64,
}

impl Capturer {
    /// Opens a screen by its `Source::id`: that screen, or nothing.
    pub fn open(source: &str) -> Result<Self> {
        let all = Monitor::enumerate()
            .map_err(|err| Error::capture(format!("could not list the screens: {err}")))?;
        let monitor = *pick(&all, source, |monitor| {
            source_id(monitor).unwrap_or_default()
        })?;
        let shared = Arc::new(Shared::default());
        // Without the yellow border Windows draws round what is captured, where this
        // Windows lets a program say so (11, and late versions of 10).
        let border = if GraphicsCaptureApi::is_border_settings_supported().unwrap_or(false) {
            DrawBorderSettings::WithoutBorder
        } else {
            DrawBorderSettings::Default
        };
        let settings = Settings::new(
            monitor,
            CursorCaptureSettings::Default,
            border,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            shared.clone(),
        );
        let control = Handler::start_free_threaded(settings)
            .map_err(|err| Error::capture(format!("could not capture the screen: {err}")))?;
        Ok(Self {
            shared,
            control: Some(control),
            current: Vec::new(),
            size: (0, 0, 0),
            seen: 0,
        })
    }

    /// Takes the newest picture, if there is one newer than the one held.
    fn take(&mut self) -> anyhow::Result<()> {
        let mut latest = self.shared.latest.lock().unwrap_or_else(|e| e.into_inner());
        // Only the very first picture is waited for.
        if self.seen == 0 && latest.count == 0 && !latest.closed {
            latest = self
                .shared
                .fresh
                .wait_timeout(latest, FIRST_PICTURE)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        if latest.closed
            || self
                .control
                .as_ref()
                .is_none_or(|control| control.is_finished())
        {
            bail!("the screen is no longer being captured");
        }
        if latest.count != self.seen {
            self.seen = latest.count;
            self.size = (latest.width, latest.height, latest.stride);
            std::mem::swap(&mut self.current, &mut latest.data);
        }
        if self.seen == 0 {
            return Err(anyhow!("no picture of the screen arrived"));
        }
        Ok(())
    }
}

impl super::Screen for Capturer {
    /// The screen as it is now: the newest picture, or the one before again if nothing on
    /// the screen has changed since.
    fn frame(&mut self) -> Result<Frame<'_>> {
        self.take().map_err(Error::capture)?;
        let (width, height, stride) = self.size;
        // Refuses rows closer together than they are wide, and fewer bytes than the
        // rows need: nothing later has to trust what the system said.
        Frame::new(&self.current, width, height, stride)
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            let _ = control.stop();
        }
    }
}
