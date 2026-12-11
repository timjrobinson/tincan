//! Windows: the screen through the Graphics Capture API (the `windows-capture` crate, which
//! hands over each new picture on a thread of its own), and the window in front from the
//! window manager. Written without a Windows machine to run it on.

use std::{
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use anyhow::{anyhow, bail, Context as _, Result};
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::{CloseHandle, HWND, RECT},
        Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST},
        System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        },
        UI::WindowsAndMessaging::{
            GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
        },
    },
};
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    frame::Frame as CapturedFrame,
    graphics_capture_api::InternalCaptureControl,
    monitor::Monitor,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings,
        SecondaryWindowSettings, Settings,
    },
};

use super::{worth_showing, Frame, Game, Source};

type HandlerError = Box<dyn std::error::Error + Send + Sync>;

pub fn supported() -> bool {
    true
}

fn source_id(index: usize) -> String {
    format!("win:{index}")
}

pub fn sources() -> Vec<Source> {
    let primary = Monitor::primary().ok();
    Monitor::enumerate()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|monitor| {
            let index = monitor.index().ok()?;
            Some(Source {
                id: source_id(index),
                name: monitor
                    .name()
                    .ok()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| format!("Screen {index}")),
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

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self(ctx.flags))
    }

    fn on_frame_arrived(&mut self, frame: &mut CapturedFrame, _control: InternalCaptureControl) -> Result<(), Self::Error> {
        let mut buffer = frame.buffer().map_err(|err| err.to_string())?;
        let (width, height, stride) = (buffer.width() as usize, buffer.height() as usize, buffer.row_pitch() as usize);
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

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.0.latest.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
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
    /// Opens a screen by its `Source::id`. The primary one if that screen is gone.
    pub fn open(source: &str) -> Result<Self> {
        let monitor = source
            .strip_prefix("win:")
            .and_then(|index| index.parse().ok())
            .and_then(|index| Monitor::from_index(index).ok())
            .or_else(|| Monitor::primary().ok())
            .context("no screen")?;
        let shared = Arc::new(Shared::default());
        let settings = Settings::new(
            monitor,
            CursorCaptureSettings::Default,
            DrawBorderSettings::Default,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            shared.clone(),
        );
        let control = Handler::start_free_threaded(settings).map_err(|err| anyhow!("could not capture the screen: {err}"))?;
        Ok(Self {
            shared,
            control: Some(control),
            current: Vec::new(),
            size: (0, 0, 0),
            seen: 0,
        })
    }

    /// The screen as it is now: the newest picture, or the one before again if nothing on
    /// the screen has changed since (Windows only sends pictures that differ).
    pub fn frame(&mut self) -> Result<Frame<'_>> {
        let mut latest = self.shared.latest.lock().unwrap_or_else(|e| e.into_inner());
        // The very first picture can take a moment.
        let patience = if self.seen == 0 { Duration::from_secs(3) } else { Duration::from_millis(50) };
        if latest.count == self.seen && !latest.closed {
            latest = self
                .shared
                .fresh
                .wait_timeout(latest, patience)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        if latest.closed || self.control.as_ref().is_none_or(|control| control.is_finished()) {
            bail!("the screen is no longer being captured");
        }
        if latest.count != self.seen {
            self.seen = latest.count;
            self.size = (latest.width, latest.height, latest.stride);
            std::mem::swap(&mut self.current, &mut latest.data);
        }
        drop(latest);
        let (width, height, stride) = self.size;
        if self.seen == 0 || width == 0 || height == 0 || self.current.len() < stride * (height - 1) + width * 4 {
            bail!("no picture of the screen arrived");
        }
        Ok(Frame {
            data: &self.current,
            width,
            height,
            stride,
        })
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            let _ = control.stop();
        }
    }
}

/// Watches for a game in full screen. Once one has been seen in front it goes on being
/// offered while its window exists, since to press the button the person has to leave it.
pub struct Detector {
    /// The window, as a number so that the detector can move between threads.
    seen: Option<(isize, Game)>,
}

impl Detector {
    pub fn new() -> Result<Self> {
        Ok(Self { seen: None })
    }

    /// What there is to offer right now, if anything.
    pub fn poll(&mut self) -> Option<Game> {
        if let Some(found) = in_front() {
            self.seen = Some(found);
        } else if let Some((window, _)) = &self.seen {
            // SAFETY: asks about a handle; a stale one is simply not a window.
            let there = unsafe { IsWindow(Some(HWND(*window as *mut _))) }.as_bool();
            if !there {
                self.seen = None;
            }
        }
        self.seen.as_ref().map(|(_, game)| game.clone())
    }
}

/// The window in front, if it covers its whole screen and is not something dull.
fn in_front() -> Option<(isize, Game)> {
    // SAFETY: plain queries about the window in front, each given a buffer of the stated size.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        // The desktop itself is a window that covers the screen.
        let mut class = [0u16; 128];
        let len = GetClassNameW(window, &mut class).max(0) as usize;
        let class = String::from_utf16_lossy(&class[..len]);
        if ["Progman", "WorkerW", "Shell_TrayWnd", "Windows.UI.Core.CoreWindow"].contains(&class.as_str()) {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(window, &mut rect).ok()?;
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let screen = info.rcMonitor;
        let covers = rect.left <= screen.left && rect.top <= screen.top && rect.right >= screen.right && rect.bottom >= screen.bottom;
        if !covers {
            return None;
        }
        let program = program_name(pid).unwrap_or_default();
        if !worth_showing(&program) {
            return None;
        }
        let mut title = [0u16; 256];
        let len = GetWindowTextW(window, &mut title).max(0) as usize;
        let title = String::from_utf16_lossy(&title[..len]).trim().to_string();
        let title = if title.is_empty() { program } else { title };
        let index = Monitor::from_raw_hmonitor(monitor.0).index().ok()?;
        Some((
            window.0 as isize,
            Game {
                title,
                source: source_id(index),
            },
        ))
    }
}

/// The name of a running program's file, without the folders or `.exe`.
fn program_name(pid: u32) -> Option<String> {
    // SAFETY: the handle is closed again, and the buffer is as long as stated.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let found = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        found.ok()?;
        let path = String::from_utf16_lossy(&path[..len as usize]);
        let file = path.rsplit(['\\', '/']).next()?;
        Some(file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file).to_string())
    }
}
