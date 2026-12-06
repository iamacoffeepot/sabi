//@ expect: returns
//@ flags: --cap-lints warn -D unused_mut
//! `--cap-lints warn` holds every lint at a warning: the crate's own `deny` and the command line's `-D`
//! both report and neither stops the compilation.
#![no_std]
#![deny(unused_variables)]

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
    value as i64
}
