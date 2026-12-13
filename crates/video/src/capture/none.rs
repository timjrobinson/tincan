//! Where there is no way to read the screen yet: nothing to show, nothing noticed.

use anyhow::{bail, Result};

use super::{Frame, Game, Source};

pub fn supported() -> bool {
    false
}

pub fn sources() -> Vec<Source> {
    Vec::new()
}

pub struct Capturer;

impl Capturer {
    pub fn open(_source: &str) -> Result<Self> {
        bail!("showing the screen is not built for this system yet")
    }

    pub fn frame(&mut self) -> Result<Frame<'_>> {
        bail!("showing the screen is not built for this system yet")
    }
}

pub struct Detector;

impl Detector {
    pub fn new() -> Result<Self> {
        bail!("showing the screen is not built for this system yet")
    }

    pub fn poll(&mut self) -> Option<Game> {
        None
    }
}
