//@ expect: fails
//! A lint raised to an error: `#![deny(unused_variables)]` and an overflowing literal.
#![no_std]
#![deny(unused_variables)]

mod support;

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let forgotten = 12;
    let small: u8 = 256;
    small as i64
}
