//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i8x16_bitmask` (`llvm.wasm.bitmask`): bit i is the sign bit of lane i. Inputs whose narrower or wider lanes have their sign bits elsewhere test the lane width.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_u32};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let inputs = [
        u8x16(0x80, 0, 0x80, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 0xff),
        u8x16_splat(0x7f),
        u8x16_splat(0x80),
        u8x16_splat(0xff),
        u8x16(0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x80),
        u16x8_splat(0x0080),
        u8x16_splat(0),
    ];
    for input in inputs {
        out_u32(i8x16_bitmask(opaque(input)) as u32);
    }
    0
}
