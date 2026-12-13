//! Where windows cannot be asked about: nothing is ever noticed.

use super::Game;
use crate::error::{Error, Result};

pub struct Front;

impl Front {
    pub fn new() -> Result<Self> {
        Err(Error::unsupported(
            "showing the screen is not built for this system yet",
        ))
    }
}

impl super::Front for Front {
    type Window = ();

    fn in_front(&mut self) -> Option<((), Game)> {
        None
    }

    fn exists(&mut self, _window: ()) -> bool {
        false
    }
}
