//! Conversation framing over byte streams for interpreted proc macro execution.

mod conversation;
mod frames;

pub use conversation::Conversation;

use std::error::Error;
use std::fmt;
use std::io;

#[derive(Debug)]
pub enum MacroFault {
    Io(io::Error),
    Request(String),
    Malformed(String),
    Ended(String),
    Finished,
}

impl fmt::Display for MacroFault {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(out, "macro I/O: {error}"),
            Self::Request(why) => write!(out, "request refused: {why}"),
            Self::Malformed(why) => write!(out, "malformed macro step: {why}"),
            Self::Ended(how) => write!(out, "macro ended unexpectedly: {how}"),
            Self::Finished => out.write_str("macro conversation had already ended"),
        }
    }
}

impl Error for MacroFault {}

impl From<io::Error> for MacroFault {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
