//! The one error curate gives on purpose.

use std::fmt;

/// Something curate declines to do. It exits 1, having touched nothing.
#[derive(Debug)]
pub struct Refused(pub String);

pub type Result<T> = std::result::Result<T, Refused>;

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Shorthand for refusing with a message.
pub fn refused<T>(message: impl Into<String>) -> Result<T> {
    Err(Refused(message.into()))
}

/// A file curate couldn't read or write. The Python curate let these escape as a traceback.
impl From<std::io::Error> for Refused {
    fn from(error: std::io::Error) -> Self {
        Refused(error.to_string())
    }
}
