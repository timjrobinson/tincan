//! Showing a screen: reading it, scaling it, encoding it as H.264. No network: the frames
//! are handed to whoever started the stream.

pub mod convert;

#[cfg(feature = "codec")]
pub mod codec;
#[cfg(any(feature = "codec", feature = "card"))]
mod encoded;

// The graphics cards' encoders. NVIDIA's is reached the same way on Linux and Windows;
// AMD's through VA-API on Linux and AMD's own library on Windows.
#[cfg(feature = "card")]
#[cfg_attr(not(all(any(target_os = "linux", windows), target_pointer_width = "64")), path = "absent.rs")]
mod nvenc;
#[cfg(all(feature = "card", any(target_os = "linux", windows), target_pointer_width = "64"))]
#[cfg_attr(target_os = "linux", path = "vaapi/mod.rs")]
#[cfg_attr(windows, path = "amf/mod.rs")]
mod amd;
#[cfg(all(feature = "card", not(all(any(target_os = "linux", windows), target_pointer_width = "64"))))]
#[cfg_attr(not(feature = "codec"), allow(unused_imports))]
use nvenc as amd;
#[cfg(all(feature = "card", any(target_os = "linux", windows), target_pointer_width = "64"))]
mod check;

#[cfg(feature = "device")]
mod screen;
#[cfg(feature = "device")]
pub use screen::{sources, supported, Capturer, Detector, Frame, Game, Source};

#[cfg(all(feature = "codec", feature = "device"))]
mod stream;
#[cfg(all(feature = "codec", feature = "device"))]
pub use stream::{Options, Stream};
