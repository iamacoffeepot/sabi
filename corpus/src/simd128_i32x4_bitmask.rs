//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i32x4_bitmask` (`llvm.wasm.bitmask`): bit i is the sign bit of lane i. Inputs whose narrower or wider lanes have their sign bits elsewhere test the lane width.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_u32};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let inputs = [
        i32x4_splat(i32::MIN),
        i32x4_splat(i32::MAX),
        u32x4_splat(0x0080_0000),
        i32x4(-1, 0, 0, -1),
        u64x2_splat(0x8000_0000_0000_0000),
        u16x8_splat(0x8000),
        i32x4(0, 0, 0, i32::MIN),
    ];
    for input in inputs {
        out_u32(i32x4_bitmask(opaque(input)) as u32);
    }
    0
}
