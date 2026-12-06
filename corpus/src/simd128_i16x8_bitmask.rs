//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i16x8_bitmask` (`llvm.wasm.bitmask`): bit i is the sign bit of lane i. Inputs whose narrower or wider lanes have their sign bits elsewhere test the lane width.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_u32};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let inputs = [
        i16x8_splat(i16::MIN),
        i16x8_splat(i16::MAX),
        u16x8_splat(0x0080),
        i16x8(0, -1, 0, -1, 0, -1, 0, -1),
        i16x8(0, 0, 0, 0, 0, 0, 0, i16::MIN),
        u32x4_splat(0x8000_0000),
        i16x8_splat(-1),
    ];
    for input in inputs {
        out_u32(i16x8_bitmask(opaque(input)) as u32);
    }
    0
}
