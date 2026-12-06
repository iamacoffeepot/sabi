//@ expect: fails
//! Errors with a note that points into `core`: the definition of the function that was called wrongly.
//! The library's source is not there to quote, so the note carries the path the library's metadata
//! records and nothing of the machine.
#![no_std]

mod support;
use support::opaque;

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut left = opaque(1_u32);
    core::mem::swap(&mut left);
    let fallback = opaque(None::<u8>).unwrap_or();
    let text: &str = "12";
    let parsed: u32 = text.parse();
    left as i64 + fallback as i64 + parsed as i64
}
