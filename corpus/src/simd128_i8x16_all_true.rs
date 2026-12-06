//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i8x16_all_true` (`llvm.wasm.alltrue`): true when every i8x lane is not zero. A lane that is not zero with a zero byte, and a vector all of whose narrower lanes are not zero but one of whose lanes is, test the lane width.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_bool};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let inputs = [
        u8x16_splat(1),
        u8x16_splat(0x80),
        u8x16_splat(0xff),
        u8x16(1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0),
        u8x16(0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1),
        u8x16_splat(0),
        u16x8_splat(0x0100),
    ];
    for input in inputs {
        out_bool(i8x16_all_true(opaque(input)));
    }
    0
}
