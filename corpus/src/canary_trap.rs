//@ expect: returns
//! Proves the harness: under `--cfg rp_break` the program traps where it otherwise returns.
#![no_std]

mod support;
use support::{opaque, out_u32};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    out_u32(7);
    let divisor = if cfg!(rp_break) { 0 } else { 3 };
    opaque(21i64) / opaque(divisor)
}
