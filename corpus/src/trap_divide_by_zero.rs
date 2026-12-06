//@ expect: traps
//! Integer division by zero panics, and a panic traps.
#![no_std]

mod support;
use support::opaque;

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    opaque(100i64) / opaque(0i64)
}
