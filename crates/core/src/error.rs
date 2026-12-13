//! Errors the interface has to tell apart. Everything else is a message for a person.

use std::fmt;

/// A stable name for a kind of failure. The interface matches on these, never on wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// The data has a password and it has not been given yet.
    Locked,
    BadPassword,
    /// An image's bytes are not on this device. They may arrive: the `image` event says so.
    NotHere,
    /// Another copy of the app is running on the same data.
    InUse,
    Other,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::Locked => "locked",
            Code::BadPassword => "bad_password",
            Code::NotHere => "not_here",
            Code::InUse => "in_use",
            Code::Other => "error",
        }
    }

    /// An error carrying this code, for `?` and `bail!` to pass along.
    pub fn error(self, message: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Coded {
            code: self,
            message: message.into(),
        })
    }

    /// The code an error carries, however much context has been wrapped round it.
    pub fn of(err: &anyhow::Error) -> Code {
        err.chain()
            .find_map(|cause| cause.downcast_ref::<Coded>())
            .map_or(Code::Other, |coded| coded.code)
    }
}

#[derive(Debug)]
struct Coded {
    code: Code,
    message: String,
}

impl fmt::Display for Coded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Coded {}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn a_code_survives_added_context() {
        let err = Err::<(), _>(Code::NotHere.error("gone"))
            .context("while showing a picture")
            .unwrap_err();
        assert_eq!(Code::of(&err), Code::NotHere);
        assert_eq!(Code::of(&anyhow::anyhow!("plain")), Code::Other);
    }
}
