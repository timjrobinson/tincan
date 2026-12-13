//! X11: the screen through the shared-memory extension, with the pointer drawn on from
//! XFixes (the server leaves it out). This has run.
//!
//! Not on Wayland, where an X connection only ever sees other X programs, nor in Steam's
//! game mode: `supported()` is false there and nothing is offered.
//!
//! The screen is one monitor, found by its name each time it is opened. While it is
//! being read, any change to the arrangement of monitors makes the next read fail, so
//! that the stream opens it again and reads where the monitor now is.

use std::os::fd::AsRawFd;

use anyhow::{bail, ensure, Context};
use x11rb::{
    connection::Connection,
    protocol::{
        randr::{self, ConnectionExt as _},
        shm::{self, ConnectionExt as _},
        xfixes::{self, ConnectionExt as _},
        xproto::{Atom, ConnectionExt as _, ImageFormat, ImageOrder, Window},
        Event,
    },
    rust_connection::RustConnection,
};

use super::{pick, Source};
use crate::{
    error::{Error, Result},
    picture::Frame,
};

pub fn supported() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let wayland =
        set("WAYLAND_DISPLAY") || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland");
    let gamescope = set("GAMESCOPE_WAYLAND_DISPLAY")
        || std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|v| v == "gamescope");
    set("DISPLAY") && !wayland && !gamescope
}

pub(crate) struct Monitor {
    /// Nothing for the whole of the X screen, where the server lists no monitors.
    name: Option<String>,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    primary: bool,
}

pub(crate) fn monitors(conn: &RustConnection, screen: usize) -> Vec<Monitor> {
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
            name: Some(atom_name(conn, m.name).unwrap_or_else(|| "Screen".into())),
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
            name: None,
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

/// A monitor by its name; the whole X screen as something no monitor is called.
pub(crate) fn source_id(monitor: &Monitor) -> String {
    match &monitor.name {
        Some(name) => format!("x11:{name}"),
        None => "x11-root".into(),
    }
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
            name: m.name.clone().unwrap_or_else(|| "Screen".into()),
            width: m.width as u32,
            height: m.height as u32,
            primary: m.primary,
        })
        .collect()
}

/// The pointer's picture, kept until the server says it has changed.
struct Pointer {
    width: usize,
    xhot: i32,
    yhot: i32,
    /// Alpha, red, green, blue from the top bits down, already multiplied by the alpha.
    pixels: Vec<u32>,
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
    /// Whether the server can say what the pointer looks like.
    pointers: bool,
    pointer: Option<Pointer>,
}

// The mapping is ours alone, and only touched through `&mut self`.
unsafe impl Send for Capturer {}

impl Capturer {
    /// Opens a screen by its `Source::id`: that screen, or nothing.
    pub fn open(source: &str) -> Result<Self> {
        if !supported() {
            return Err(Error::unsupported(
                "showing the screen only works under X11 so far",
            ));
        }
        Self::connect(source).map_err(Error::capture)
    }

    fn connect(source: &str) -> anyhow::Result<Self> {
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
            bits == 32
                && setup.image_byte_order == ImageOrder::LSB_FIRST
                && visual.red_mask == 0xff0000
                && visual.blue_mask == 0xff,
            "the display's pixel format is not one Tincan can read"
        );
        // Asked for before the monitors are looked at, so that no change falls between.
        let changes = randr::NotifyMask::SCREEN_CHANGE
            | randr::NotifyMask::CRTC_CHANGE
            | randr::NotifyMask::OUTPUT_CHANGE;
        let _ = conn.randr_select_input(root.root, changes);
        let all = monitors(&conn, screen);
        let monitor = pick(&all, source, source_id)?;
        // Kept inside the X screen: asking for anything beyond it is an error.
        let x = monitor.x.max(0);
        let y = monitor.y.max(0);
        let width = monitor
            .width
            .min(root.width_in_pixels.saturating_sub(x as u16));
        let height = monitor
            .height
            .min(root.height_in_pixels.saturating_sub(y as u16));
        ensure!(width >= 16 && height >= 16, "the screen is too small");
        let root = root.root;

        conn.shm_query_version()?
            .reply()
            .context("no shared memory with the display")?;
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
        let pointers = conn
            .xfixes_query_version(4, 0)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some();
        if pointers {
            // Told when the pointer changes its look, so that it need not be fetched
            // with every picture.
            let _ = conn.xfixes_select_cursor_input(root, xfixes::CursorNotifyMask::DISPLAY_CURSOR);
        }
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
            pointers,
            pointer: None,
        })
    }

    /// What the server has said since the last picture. Fails if the monitors were
    /// rearranged: the rectangle being read may no longer be the screen chosen.
    fn news(&mut self) -> anyhow::Result<()> {
        let mut rearranged = false;
        while let Some(event) = self.conn.poll_for_event()? {
            match event {
                Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) => rearranged = true,
                Event::XfixesCursorNotify(_) => self.pointer = None,
                _ => {}
            }
        }
        ensure!(!rearranged, "the screens were rearranged");
        Ok(())
    }

    fn read(&mut self) -> anyhow::Result<()> {
        self.news()?;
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
        if self.pointers {
            self.draw_pointer();
        }
        Ok(())
    }

    fn draw_pointer(&mut self) {
        if self.pointer.is_none() {
            let Some(image) = self
                .conn
                .xfixes_get_cursor_image()
                .ok()
                .and_then(|c| c.reply().ok())
            else {
                return;
            };
            self.pointer = Some(Pointer {
                width: image.width.max(1) as usize,
                xhot: image.xhot as i32,
                yhot: image.yhot as i32,
                pixels: image.cursor_image,
            });
        }
        let Some(at) = self
            .conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            return;
        };
        let Some(pointer) = &self.pointer else {
            return;
        };
        // SAFETY: the mapping is `len` bytes and lives as long as `self`; the server only
        // writes to it while answering a request to read the screen.
        let data = unsafe { std::slice::from_raw_parts_mut(self.pixels, self.len) };
        let (width, height) = (self.width as i32, self.height as i32);
        let left = at.root_x as i32 - pointer.xhot - self.x as i32;
        let top = at.root_y as i32 - pointer.yhot - self.y as i32;
        for (row, line) in pointer.pixels.chunks(pointer.width).enumerate() {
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

impl super::Screen for Capturer {
    fn frame(&mut self) -> Result<Frame<'_>> {
        self.read().map_err(Error::capture)?;
        // SAFETY: the mapping is `len` bytes and lives as long as `self`; the server only
        // writes to it while answering the request `read` made and waited for.
        let data = unsafe { std::slice::from_raw_parts(self.pixels, self.len) };
        Frame::new(
            data,
            self.width as usize,
            self.height as usize,
            self.width as usize * 4,
        )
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
