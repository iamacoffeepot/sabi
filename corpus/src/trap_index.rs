//@ expect: traps
//! An index past the end of a slice panics, and a panic traps.
#![no_std]

mod support;
use support::opaque;

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let values = [10i64, 20, 30];
    let slice: &[i64] = opaque(&values);
    slice[opaque(3usize)]
}
