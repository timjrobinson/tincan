//! X11: the screen through the shared-memory extension, the pointer drawn on from XFixes
//! (the server leaves it out), and the window in front from the window manager's hints.
//!
//! Not on Wayland, where an X connection only ever sees other X programs, nor in Steam's
//! game mode: `supported()` is false there and nothing is offered.

use std::os::fd::AsRawFd;

use anyhow::{bail, ensure, Context, Result};
use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        shm::{self, ConnectionExt as _},
        xfixes::ConnectionExt as _,
        xproto::{Atom, AtomEnum, ConnectionExt as _, ImageFormat, ImageOrder, MapState, Window},
    },
    rust_connection::RustConnection,
};

use super::{worth_showing, Frame, Game, Source};

pub fn supported() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let wayland = set("WAYLAND_DISPLAY") || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland");
    set("DISPLAY") && !wayland && !set("GAMESCOPE_WAYLAND_DISPLAY")
}

struct Monitor {
    name: String,
    x: i16,
    y: i16,
    width: u16,
    height: u16,
    primary: bool,
}

fn monitors(conn: &RustConnection, screen: usize) -> Vec<Monitor> {
    let root = &conn.setup().roots[screen];
    let listed = conn
        .randr_get_monitors(root.root, true)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.monitors)
        .unwrap_or_default();
    let mut found: Vec<Monitor> = listed
        .into_iter()
        .filter(|m| m.width > 1 && m.height > 1)
        .map(|m| Monitor {
            name: atom_name(conn, m.name).unwrap_or_else(|| "Screen".into()),
            x: m.x,
            y: m.y,
            width: m.width,
            height: m.height,
            primary: m.primary,
        })
        .collect();
    if found.is_empty() {
        // No RandR: the whole of the X screen is the one thing to show.
        found.push(Monitor {
            name: "Screen".into(),
            x: 0,
            y: 0,
            width: root.width_in_pixels,
            height: root.height_in_pixels,
            primary: true,
        });
    }
    if !found.iter().any(|m| m.primary) {
        found[0].primary = true;
    }
    found
}

fn atom_name(conn: &RustConnection, atom: Atom) -> Option<String> {
    let reply = conn.get_atom_name(atom).ok()?.reply().ok()?;
    Some(String::from_utf8_lossy(&reply.name).into_owned())
}

fn source_id(monitor: &Monitor) -> String {
    format!("x11:{}", monitor.name)
}

pub fn sources() -> Vec<Source> {
    if !supported() {
        return Vec::new();
    }
    let Ok((conn, screen)) = x11rb::connect(None) else {
        return Vec::new();
    };
    monitors(&conn, screen)
        .iter()
        .map(|m| Source {
            id: source_id(m),
            name: m.name.clone(),
            width: m.width as u32,
            height: m.height as u32,
            primary: m.primary,
        })
        .collect()
}

pub struct Capturer {
    conn: RustConnection,
    root: Window,
    x: i16,
    y: i16,
    width: u16,
    height: u16,
    segment: shm::Seg,
    pixels: *mut u8,
    len: usize,
    pointer: bool,
}

// The mapping is ours alone, and only touched through `&mut self`.
unsafe impl Send for Capturer {}

impl Capturer {
    /// Opens a screen by its `Source::id`. The primary one if that screen is gone.
    pub fn open(source: &str) -> Result<Self> {
        ensure!(supported(), "showing the screen only works under X11 so far");
        let (conn, screen) = x11rb::connect(None).context("could not reach the display")?;
        let setup = conn.setup();
        let root = &setup.roots[screen];
        // Only the usual layout: 32 bits a pixel, blue first.
        let visual = root
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == root.root_visual)
            .context("no visual")?;
        let bits = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == root.root_depth)
            .map_or(0, |f| f.bits_per_pixel);
        ensure!(
            bits == 32 && setup.image_byte_order == ImageOrder::LSB_FIRST && visual.red_mask == 0xff0000 && visual.blue_mask == 0xff,
            "the display's pixel format is not one Tincan can read"
        );
        let all = monitors(&conn, screen);
        let monitor = all
            .iter()
            .find(|m| source_id(m) == source)
            .or_else(|| all.iter().find(|m| m.primary))
            .context("no screen")?;
        // Kept inside the X screen: asking for anything beyond it is an error.
        let x = monitor.x.max(0);
        let y = monitor.y.max(0);
        let width = monitor.width.min(root.width_in_pixels.saturating_sub(x as u16));
        let height = monitor.height.min(root.height_in_pixels.saturating_sub(y as u16));
        ensure!(width >= 16 && height >= 16, "the screen is too small");
        let root = root.root;

        conn.shm_query_version()?.reply().context("no shared memory with the display")?;
        let len = width as usize * height as usize * 4;
        let segment = conn.generate_id()?;
        let created = conn
            .shm_create_segment(segment, len as u32, false)?
            .reply()
            .context("no shared memory with the display")?;
        // SAFETY: maps the segment the server just made, for as long as `self` lives.
        let pixels = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                created.shm_fd.as_raw_fd(),
                0,
            )
        };
        if pixels == libc::MAP_FAILED {
            let _ = conn.shm_detach(segment);
            bail!("could not map the screen's memory");
        }
        let pointer = conn
            .xfixes_query_version(4, 0)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some();
        Ok(Self {
            conn,
            root,
            x,
            y,
            width,
            height,
            segment,
            pixels: pixels.cast(),
            len,
            pointer,
        })
    }

    /// The screen as it is now. Fails once the screen has changed shape: open it again.
    pub fn frame(&mut self) -> Result<Frame<'_>> {
        self.conn
            .shm_get_image(
                self.root,
                self.x,
                self.y,
                self.width,
                self.height,
                !0,
                ImageFormat::Z_PIXMAP.into(),
                self.segment,
                0,
            )?
            .reply()
            .context("could not read the screen")?;
        // SAFETY: the mapping is `len` bytes and lives as long as `self`; the server only
        // writes to it while answering the request above.
        let data = unsafe { std::slice::from_raw_parts_mut(self.pixels, self.len) };
        if self.pointer {
            self.draw_pointer(data);
        }
        Ok(Frame {
            data,
            width: self.width as usize,
            height: self.height as usize,
            stride: self.width as usize * 4,
        })
    }

    fn draw_pointer(&self, data: &mut [u8]) {
        let Some(image) = self.conn.xfixes_get_cursor_image().ok().and_then(|c| c.reply().ok()) else {
            return;
        };
        let (width, height) = (self.width as i32, self.height as i32);
        let left = image.x as i32 - image.xhot as i32 - self.x as i32;
        let top = image.y as i32 - image.yhot as i32 - self.y as i32;
        for (row, line) in image.cursor_image.chunks(image.width.max(1) as usize).enumerate() {
            let y = top + row as i32;
            if y < 0 || y >= height {
                continue;
            }
            for (column, &argb) in line.iter().enumerate() {
                let x = left + column as i32;
                let alpha = argb >> 24;
                if x < 0 || x >= width || alpha == 0 {
                    continue;
                }
                // The pointer's colours come already multiplied by its alpha.
                let at = (y * width + x) as usize * 4;
                for (channel, shift) in [(0, 0), (1, 8), (2, 16)] {
                    let over = (argb >> shift) & 0xff;
                    let under = data[at + channel] as u32;
                    data[at + channel] = (over + under * (255 - alpha) / 255).min(255) as u8;
                }
            }
        }
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        let _ = self.conn.shm_detach(self.segment);
        let _ = self.conn.flush();
        // SAFETY: the mapping made in `open`, not used after this.
        unsafe {
            libc::munmap(self.pixels.cast(), self.len);
        }
    }
}

/// Watches for a game in full screen. Once one has been seen in front it goes on being
/// offered while its window exists, since to press the button the person has to leave it.
pub struct Detector {
    conn: RustConnection,
    screen: usize,
    root: Window,
    active_window: Atom,
    state: Atom,
    fullscreen: Atom,
    name: Atom,
    utf8: Atom,
    pid: Atom,
    seen: Option<(Window, Game)>,
}

impl Detector {
    pub fn new() -> Result<Self> {
        ensure!(supported(), "only under X11 so far");
        let (conn, screen) = x11rb::connect(None).context("could not reach the display")?;
        let root = conn.setup().roots[screen].root;
        let atom = |name: &str| -> Result<Atom> { Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom) };
        Ok(Self {
            active_window: atom("_NET_ACTIVE_WINDOW")?,
            state: atom("_NET_WM_STATE")?,
            fullscreen: atom("_NET_WM_STATE_FULLSCREEN")?,
            name: atom("_NET_WM_NAME")?,
            utf8: atom("UTF8_STRING")?,
            pid: atom("_NET_WM_PID")?,
            conn,
            screen,
            root,
            seen: None,
        })
    }

    /// What there is to offer right now, if anything.
    pub fn poll(&mut self) -> Option<Game> {
        if let Some(found) = self.in_front() {
            self.seen = Some(found);
        } else if let Some((window, _)) = &self.seen {
            // Closed, or no longer a window anyone could look at.
            let there = self
                .conn
                .get_window_attributes(*window)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|a| a.map_state != MapState::UNMAPPED || self.words(*window, self.state).is_some());
            if !there {
                self.seen = None;
            }
        }
        self.seen.as_ref().map(|(_, game)| game.clone())
    }

    fn numbers(&self, window: Window, property: Atom) -> Option<Vec<u32>> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 64)
            .ok()?
            .reply()
            .ok()?;
        let numbers = reply.value32()?.collect();
        Some(numbers)
    }

    fn words(&self, window: Window, property: Atom) -> Option<Vec<u8>> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 256)
            .ok()?
            .reply()
            .ok()?;
        (reply.format == 8 || reply.format == 32).then_some(reply.value)
    }

    /// The window in front, if it fills a screen and is not something dull.
    fn in_front(&self) -> Option<(Window, Game)> {
        let window = *self.numbers(self.root, self.active_window)?.first()?;
        if window == 0 || !self.numbers(window, self.state)?.contains(&self.fullscreen) {
            return None;
        }
        if self.numbers(window, self.pid).and_then(|v| v.first().copied()) == Some(std::process::id()) {
            return None;
        }
        // WM_CLASS is two names, each ended by a zero: the second is the program's.
        let class = self.words(window, AtomEnum::WM_CLASS.into()).unwrap_or_default();
        let mut names = class.split(|b| *b == 0).filter(|part| !part.is_empty());
        let (instance, program) = (names.next(), names.next());
        let program = String::from_utf8_lossy(program.or(instance).unwrap_or_default()).into_owned();
        let instance = String::from_utf8_lossy(instance.unwrap_or_default()).into_owned();
        if !worth_showing(&program) || !worth_showing(&instance) {
            return None;
        }
        let title = self
            .conn
            .get_property(false, window, self.name, self.utf8, 0, 256)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| reply.value)
            .filter(|title| !title.is_empty())
            .or_else(|| self.words(window, AtomEnum::WM_NAME.into()))
            .map(|title| String::from_utf8_lossy(&title).trim().to_string())
            .filter(|title| !title.is_empty())
            .unwrap_or(program);
        // The screen its middle is on.
        let size = self.conn.get_geometry(window).ok()?.reply().ok()?;
        let place = self
            .conn
            .translate_coordinates(window, self.root, (size.width / 2) as i16, (size.height / 2) as i16)
            .ok()?
            .reply()
            .ok()?;
        let all = monitors(&self.conn, self.screen);
        let inside = |m: &&Monitor| {
            (m.x..m.x.saturating_add_unsigned(m.width)).contains(&place.dst_x)
                && (m.y..m.y.saturating_add_unsigned(m.height)).contains(&place.dst_y)
        };
        let monitor = all.iter().find(inside).or_else(|| all.iter().find(|m| m.primary))?;
        Some((
            window,
            Game {
                title,
                source: source_id(monitor),
            },
        ))
    }
}
