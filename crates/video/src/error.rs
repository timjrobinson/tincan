//! What can go wrong, sorted by what the caller can do about it. The stream thread
//! (`stream`) is the caller that matters: a screen that cannot be read is opened again, a
//! graphics card that fails is swapped for the software encoder, and something this
//! system cannot do at all ends the stream at once.

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// The screen could not be opened or read. It may have changed shape: opening it
    /// again is worth a try.
    Capture(String),
    /// An encoder could not be made, or failed on a picture. `hardware` says whether it
    /// was the graphics card's, in which case the software encoder is still to be tried.
    Encoder { hardware: bool, message: String },
    /// Not something this system, or this build, does. Trying again changes nothing.
    Unsupported(String),
}

pub type Result<T> = std::result::Result<T, Error>;

// Which of these a build uses goes by its features.
#[allow(dead_code)]
impl Error {
    pub(crate) fn capture(err: impl fmt::Display) -> Self {
        Self::Capture(format!("{err:#}"))
    }

    pub(crate) fn encoder(hardware: bool, err: impl fmt::Display) -> Self {
        Self::Encoder {
            hardware,
            message: format!("{err:#}"),
        }
    }

    pub(crate) fn unsupported(what: impl Into<String>) -> Self {
        Self::Unsupported(what.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capture(message) | Self::Unsupported(message) | Self::Encoder { message, .. } => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for Error {}
