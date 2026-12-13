//! Reading the screen: a whole one, never a single window. X11 on Linux (`x11`), the
//! Graphics Capture API on Windows (`windows`, never run), nothing elsewhere (`none`).
//!
//! A screen is opened by the `Source::id` the person chose, and by nothing else: if that
//! screen is gone, or the name now fits more than one, opening fails. It never falls
//! back to another screen, which would show something nobody agreed to show.

#[cfg(not(any(target_os = "linux", windows)))]
mod none;
#[cfg(windows)]
pub(crate) mod windows;
#[cfg(target_os = "linux")]
pub(crate) mod x11;

#[cfg(not(any(target_os = "linux", windows)))]
use none as sys;
#[cfg(windows)]
use windows as sys;
#[cfg(target_os = "linux")]
use x11 as sys;

pub use sys::{sources, supported};

use crate::{error::Result, picture::Frame};

/// A screen that can be shown.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// What to open it by: the screen's own name on this computer. It goes on meaning
    /// that screen while it is plugged in, wherever it is moved to.
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// A screen being read.
pub trait Screen {
    /// The screen as it is now. Fails once the screen has changed shape or gone: open
    /// it again, which finds out which.
    fn frame(&mut self) -> Result<Frame<'_>>;
}

/// Opens a screen by its `Source::id`.
pub fn open(source: &str) -> Result<Box<dyn Screen>> {
    Ok(Box::new(sys::Capturer::open(source)?))
}

/// Picks the one screen `id` names out of those there are, by `id_of`.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub(crate) fn pick<'a, T>(all: &'a [T], id: &str, id_of: impl Fn(&T) -> String) -> Result<&'a T> {
    let mut matching = all.iter().filter(|screen| id_of(screen) == id);
    match (matching.next(), matching.next()) {
        (Some(screen), None) => Ok(screen),
        (None, _) => Err(crate::Error::capture(
            "the screen being shown is no longer there",
        )),
        (Some(_), Some(_)) => Err(crate::Error::capture(
            "more than one screen goes by that name now: choose again",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_is_opened_by_its_own_name_or_not_at_all() {
        let all = ["x11:DP-1", "x11:HDMI-1", "x11:HDMI-1"];
        let id = |s: &&str| s.to_string();
        assert_eq!(pick(&all, "x11:DP-1", id).unwrap(), &"x11:DP-1");
        // Gone: not the first, not the primary, nothing.
        assert!(pick(&all, "x11:DP-2", id).is_err());
        assert!(pick(&all[..0], "x11:DP-1", id).is_err());
        // Two of one name: nothing either.
        assert!(pick(&all, "x11:HDMI-1", id).is_err());
    }
}
