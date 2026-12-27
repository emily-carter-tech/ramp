use std::fmt;

/// Errors returned by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// libmpv returned a negative error code.
    Mpv(i32),
    /// The underlying handle has been destroyed.
    Uninitialized,
    /// Invalid argument supplied by caller.
    InvalidArgument(String),
    /// A string contained an interior NUL byte.
    InteriorNul,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Mpv(code) => write!(f, "libmpv error {code}"),
            Error::Uninitialized => write!(f, "player not initialized"),
            Error::InvalidArgument(s) => write!(f, "invalid argument: {s}"),
            Error::InteriorNul => write!(f, "string contains interior NUL"),
        }
    }
}

impl std::error::Error for Error {}

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Convert a libmpv return code into a [`Result`].
pub fn check(code: i32) -> Result<()> {
    if code < 0 {
        Err(Error::Mpv(code))
    } else {
        Ok(())
    }
}

/// Shorthand for [`Error::InvalidArgument`].
pub fn invalid<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::InvalidArgument(msg.into()))
}
