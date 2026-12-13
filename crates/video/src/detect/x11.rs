//! X11: the window in front, from the window manager's hints.

use anyhow::Context;
use x11rb::{
    connection::Connection,
    protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, MapState, Window},
    rust_connection::RustConnection,
};

use super::{worth_showing, Game};
use crate::{
    capture::x11::{monitors, source_id, supported, Monitor},
    error::{Error, Result},
};

pub struct Front {
    conn: RustConnection,
    screen: usize,
    root: Window,
    active_window: Atom,
    state: Atom,
    fullscreen: Atom,
    name: Atom,
    utf8: Atom,
    pid: Atom,
}

impl Front {
    pub fn new() -> Result<Self> {
        if !supported() {
            return Err(Error::unsupported("only under X11 so far"));
        }
        Self::connect().map_err(Error::capture)
    }

    fn connect() -> anyhow::Result<Self> {
        let (conn, screen) = x11rb::connect(None).context("could not reach the display")?;
        let root = conn.setup().roots[screen].root;
        let atom = |name: &str| -> anyhow::Result<Atom> {
            Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
        };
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
        })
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
}

impl super::Front for Front {
    type Window = Window;

    /// The window in front, if it fills a screen and is not something dull.
    fn in_front(&mut self) -> Option<(Window, Game)> {
        let window = *self.numbers(self.root, self.active_window)?.first()?;
        if window == 0 || !self.numbers(window, self.state)?.contains(&self.fullscreen) {
            return None;
        }
        if self
            .numbers(window, self.pid)
            .and_then(|v| v.first().copied())
            == Some(std::process::id())
        {
            return None;
        }
        // WM_CLASS is two names, each ended by a zero: the second is the program's.
        let class = self
            .words(window, AtomEnum::WM_CLASS.into())
            .unwrap_or_default();
        let mut names = class.split(|b| *b == 0).filter(|part| !part.is_empty());
        let (instance, program) = (names.next(), names.next());
        let program =
            String::from_utf8_lossy(program.or(instance).unwrap_or_default()).into_owned();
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
            .translate_coordinates(
                window,
                self.root,
                (size.width / 2) as i16,
                (size.height / 2) as i16,
            )
            .ok()?
            .reply()
            .ok()?;
        let all = monitors(&self.conn, self.screen);
        let inside = |m: &&Monitor| {
            (m.x..m.x.saturating_add_unsigned(m.width)).contains(&place.dst_x)
                && (m.y..m.y.saturating_add_unsigned(m.height)).contains(&place.dst_y)
        };
        let monitor = all.iter().find(inside)?;
        Some((
            window,
            Game {
                title,
                source: source_id(monitor),
            },
        ))
    }

    /// Closed, or no longer a window anyone could look at.
    fn exists(&mut self, window: Window) -> bool {
        self.conn
            .get_window_attributes(window)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|a| {
                a.map_state != MapState::UNMAPPED || self.words(window, self.state).is_some()
            })
    }
}
