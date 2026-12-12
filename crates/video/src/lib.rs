//! Showing a screen: reading it, scaling it, encoding it as H.264. No network: the frames
//! are handed to whoever started the stream.

pub mod convert;

#[cfg(feature = "codec")]
pub mod codec;
#[cfg(any(feature = "codec", feature = "nvenc"))]
mod encoded;
#[cfg(feature = "nvenc")]
#[cfg_attr(not(all(any(target_os = "linux", windows), target_pointer_width = "64")), path = "nvenc/none.rs")]
mod nvenc;

#[cfg(feature = "device")]
mod screen;
#[cfg(feature = "device")]
pub use screen::{sources, supported, Capturer, Detector, Frame, Game, Source};

#[cfg(all(feature = "codec", feature = "device"))]
mod stream;
#[cfg(all(feature = "codec", feature = "device"))]
pub use stream::{Options, Stream};
