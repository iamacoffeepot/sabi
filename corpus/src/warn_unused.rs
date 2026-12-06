//@ expect: returns
//! Compiles with warnings: the warnings are part of the result and must equal native rustc's.
#![no_std]

mod support;
use support::{opaque, out_u32};

fn helper(input: u32) -> u32 {
    let unused = input * 2;
    let mut never_changed = input + 1;
    never_changed
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let value = helper(opaque(41));
    out_u32(value);
    opaque(Some(value)).ok_or(());
    value as i64
}
