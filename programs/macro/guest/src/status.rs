//! Exit statuses of a macro program.
//!
//! A macro's panic is a result and ends with [`FINISHED`]. The other statuses are faults of the run that are ours,
//! kept apart from a panic so that they are never reported as the macro's.

use std::fmt;
use std::process;

/// The expansion reached `Done` or `Panicked`.
pub const FINISHED: i32 = 0;
/// The request frame was missing or malformed.
pub const BAD_REQUEST: i32 = 40;
/// The request names a macro the table does not have.
pub const NO_SUCH_MACRO: i32 = 41;
/// Standard input or output failed in the middle of the conversation.
pub const BROKEN_CONVERSATION: i32 = 42;

pub fn fail(status: i32, reason: fmt::Arguments<'_>) -> ! {
    eprintln!("wasm-rustc-macro-guest: {reason}");
    process::exit(status)
}
