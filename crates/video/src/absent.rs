//! Stands in for a graphics card's encoder on a system that has no such thing to look
//! for: the same interface, never available.

// Each encoder uses part of this.
#![allow(dead_code)]

use anyhow::{bail, Result};

use crate::{convert::Planes, encoded::Encoded};

pub fn available() -> bool {
    false
}

pub fn problem() -> Option<&'static str> {
    Some("not on this system")
}

pub struct Encoder;

impl Encoder {
    pub fn new(_width: usize, _height: usize, _fps: u32) -> Result<Self> {
        bail!("no such encoder on this system")
    }

    pub fn set_overlapped(&mut self, _overlapped: bool) {}

    pub fn encode(&mut self, _picture: &Planes, _ts: u64, _key: bool) -> Result<Option<Encoded<'_>>> {
        bail!("no such encoder on this system")
    }

    pub fn encode_bgra(&mut self, _bgra: &[u8], _stride: usize, _ts: u64, _key: bool) -> Result<Option<Encoded<'_>>> {
        bail!("no such encoder on this system")
    }
}
