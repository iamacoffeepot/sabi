//@ expect: traps
//! An explicit `panic!` reached through a match arm traps, after earlier arms returned normally.
#![no_std]

mod support;
use support::{opaque, out_u32};

fn classify(value: u32) -> u32 {
    match value {
        0..=9 => 1,
        10..=99 => 2,
        _ => panic!("value {value} is out of range"),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    out_u32(classify(opaque(5)));
    out_u32(classify(opaque(50)));
    classify(opaque(500)) as i64
}
