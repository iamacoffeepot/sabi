//@ expect: traps
//! `unwrap` on the `None` of an overflowing checked addition panics, and a panic traps.
#![no_std]

mod support;
use support::{opaque, out_u32};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    out_u32(1);
    let sum = opaque(u32::MAX).checked_add(opaque(1)).unwrap();
    out_u32(sum);
    sum as i64
}
