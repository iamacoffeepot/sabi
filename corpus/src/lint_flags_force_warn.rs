//@ expect: returns
//@ flags: --force-warn unused_variables -A unused_mut -W unsafe_code
//! Lint levels from the command line against levels in the source: `--force-warn` reports through an
//! `allow` attribute, `-A` silences a lint that warns by default, `-W` turns on one that is off.
#![no_std]

mod support;
use support::{opaque, out_u32};

#[allow(unused_variables)]
fn helper(input: u32) -> u32 {
    let unused = input * 2;
    let mut never_changed = input + 1;
    never_changed
}

fn read(pointer: *const u32) -> u32 {
    unsafe { pointer.read() }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let value = helper(opaque(41));
    out_u32(read(&value));
    value as i64
}
