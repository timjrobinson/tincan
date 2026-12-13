//! Windows: the window in front, from the window manager. **Written without a Windows
//! machine to run it on: only type-checked.**

use windows::{
    core::PWSTR,
    Win32::{
        Foundation::{CloseHandle, HWND, RECT},
        Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        },
        System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
        UI::WindowsAndMessaging::{
            GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect, GetWindowTextW,
            GetWindowThreadProcessId, IsWindow, GWL_STYLE, WS_CAPTION,
        },
    },
};
use windows_capture::monitor::Monitor;

use super::{worth_showing, Game};
use crate::{capture::windows::source_id, error::Result};

pub struct Front;

impl Front {
    pub fn new() -> Result<Self> {
        Ok(Self)
    }
}

impl super::Front for Front {
    /// The window, as a number so that the detector can move between threads.
    type Window = isize;

    fn in_front(&mut self) -> Option<(isize, Game)> {
        in_front()
    }

    fn exists(&mut self, window: isize) -> bool {
        // SAFETY: asks about a handle; a stale one is simply not a window.
        unsafe { IsWindow(Some(HWND(window as *mut _))) }.as_bool()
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
        if [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Windows.UI.Core.CoreWindow",
        ]
        .contains(&class.as_str())
        {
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
        let covers = rect.left <= screen.left
            && rect.top <= screen.top
            && rect.right >= screen.right
            && rect.bottom >= screen.bottom;
        if !covers {
            return None;
        }
        // A window with a title bar that covers the screen is an ordinary program made
        // as large as it goes (over a taskbar that hides itself), not something in full
        // screen: those have no title bar.
        if GetWindowLongW(window, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0 {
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
        let source = source_id(&Monitor::from_raw_hmonitor(monitor.0))?;
        Some((window.0 as isize, Game { title, source }))
    }
}

/// The name of a running program's file, without the folders or `.exe`.
fn program_name(pid: u32) -> Option<String> {
    // SAFETY: the handle is closed again, and the buffer is as long as stated.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let found = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        found.ok()?;
        let path = String::from_utf16_lossy(&path[..len as usize]);
        let file = path.rsplit(['\\', '/']).next()?;
        Some(
            file.strip_suffix(".exe")
                .or_else(|| file.strip_suffix(".EXE"))
                .unwrap_or(file)
                .to_string(),
        )
    }
}
