//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i64x2_bitmask` (`llvm.wasm.bitmask`): bit i is the sign bit of lane i. Inputs whose narrower or wider lanes have their sign bits elsewhere test the lane width.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_u32};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let inputs = [
        i64x2_splat(i64::MIN),
        i64x2_splat(i64::MAX),
        i64x2(-1, 0),
        i64x2(0, -1),
        i32x4(0, i32::MIN, 0, 0),
        u64x2_splat(0x8000_0000),
        u8x16(0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x80),
    ];
    for input in inputs {
        out_u32(i64x2_bitmask(opaque(input)) as u32);
    }
    0
}
