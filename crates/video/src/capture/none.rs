//! Where there is no way to read the screen yet: nothing to show.

use super::Source;
use crate::{
    error::{Error, Result},
    picture::Frame,
};

pub fn supported() -> bool {
    false
}

pub fn sources() -> Vec<Source> {
    Vec::new()
}

pub struct Capturer;

impl Capturer {
    pub fn open(_source: &str) -> Result<Self> {
        Err(Error::unsupported(
            "showing the screen is not built for this system yet",
        ))
    }
}

impl super::Screen for Capturer {
    fn frame(&mut self) -> Result<Frame<'_>> {
        Err(Error::unsupported(
            "showing the screen is not built for this system yet",
        ))
    }
}
