//! Why a run produced no result.

use wasm_rustc_program::ProgramError;
use std::fmt;

/// A fault of the attempt, as against a link the linker refused, which is a result.
#[derive(Debug)]
pub enum Fault {
    /// The run contract was not kept: an input that does not decode, an artifact that is not there.
    Program(ProgramError),
    /// The linker reported success and wrote bytes that are not a valid module. The text is the validator's.
    InvalidModule(String),
    /// The input states something the program cannot read: a linker lint's note that is not a diagnostic child.
    Input(String),
}

impl From<ProgramError> for Fault {
    fn from(error: ProgramError) -> Self {
        Self::Program(error)
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Program(error) => error.fmt(out),
            Self::InvalidModule(reason) => write!(out, "the linker wrote a module that is not valid: {reason}"),
            Self::Input(reason) => write!(out, "the link input: {reason}"),
        }
    }
}
