//! Showing a screen: reading it, scaling it, encoding it as H.264. No network: the frames
//! are handed to whoever started the stream.
//!
//! - `picture`: the two forms a picture takes (`Frame` as the screen is read, `Planes` as
//!   an encoder takes it), each only made through a constructor that checks it.
//! - `convert`: from one to the other, scaled down on the way.
//! - `encode`: H.264, on the graphics card where it has an encoder that works, otherwise
//!   in software (feature `codec`; the cards alone are `card`).
//! - `capture`, `detect`: reading a screen, noticing a game in full screen (feature
//!   `device`).
//! - `stream`: the thread that does all of it while someone watches.
//! - `error`: what can go wrong, by what the caller can do about it.

// No graphics card's encoder is reached on other systems (macOS, phones), which leaves what
// only those use without a caller there.
#![cfg_attr(
    not(any(target_os = "linux", windows)),
    allow(dead_code, unused_variables, unused_imports)
)]

pub mod convert;
mod error;
mod picture;
mod pool;

pub use error::{Error, Result};
pub use picture::{Frame, Planes};

#[cfg(any(feature = "codec", feature = "card"))]
pub mod encode;

#[cfg(feature = "device")]
mod capture;
#[cfg(feature = "device")]
mod detect;
#[cfg(feature = "device")]
pub use capture::{open, sources, supported, Screen, Source};
#[cfg(feature = "device")]
pub use detect::{Detector, Game};

#[cfg(all(feature = "codec", feature = "device"))]
mod stream;
#[cfg(all(feature = "codec", feature = "device"))]
pub use stream::{Options, Stream};
