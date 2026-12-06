//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i16x8_all_true` (`llvm.wasm.alltrue`): true when every i16 lane is not zero. A lane that is not zero with a zero byte, and a vector all of whose narrower lanes are not zero but one of whose lanes is, test the lane width.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_bool};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let inputs = [
        i16x8_splat(i16::MIN),
        i16x8_splat(1),
        i16x8_splat(-1),
        u16x8_splat(0x0100),
        i16x8(1, 1, 1, 1, 1, 1, 1, 0),
        i16x8(0, 1, 1, 1, 1, 1, 1, 1),
        u32x4_splat(0x0001_0000),
        u8x16_splat(1),
    ];
    for input in inputs {
        out_bool(i16x8_all_true(opaque(input)));
    }
    0
}
