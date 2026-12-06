//@ expect: fails
//@ flags: -D warnings
//! `-D warnings` on the command line turns each warning into an error, and each says which flag did it.
#![no_std]

mod support;
use support::opaque;

fn helper(input: u32) -> u32 {
    let unused = input * 2;
    let mut never_changed = input + 1;
    never_changed
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    helper(opaque(1)) as i64
}
