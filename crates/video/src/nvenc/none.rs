//! Where there is no NVIDIA encoder to look for: the same interface, never available.

// Without `codec` nothing uses this: it is then only being type-checked.
#![cfg_attr(not(feature = "codec"), allow(dead_code))]

use anyhow::{bail, Result};

use crate::{convert::Planes, encoded::Encoded};

pub fn available() -> bool {
    false
}

pub struct Encoder;

impl Encoder {
    pub fn new(_width: usize, _height: usize, _fps: u32) -> Result<Self> {
        bail!("no NVIDIA encoder on this system")
    }

    pub fn set_overlapped(&mut self, _overlapped: bool) {}

    pub fn encode(&mut self, _picture: &Planes, _ts: u64, _key: bool) -> Result<Option<Encoded<'_>>> {
        bail!("no NVIDIA encoder on this system")
    }

    pub fn encode_bgra(&mut self, _bgra: &[u8], _stride: usize, _ts: u64, _key: bool) -> Result<Option<Encoded<'_>>> {
        bail!("no NVIDIA encoder on this system")
    }
}
