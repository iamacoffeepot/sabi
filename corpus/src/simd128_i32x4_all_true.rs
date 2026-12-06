//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i32x4_all_true` (`llvm.wasm.alltrue`): true when every i32 lane is not zero. A lane that is not zero with a zero byte, and a vector all of whose narrower lanes are not zero but one of whose lanes is, test the lane width.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_bool};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let inputs = [
        i32x4_splat(i32::MIN),
        i32x4_splat(1),
        i32x4_splat(-1),
        u32x4_splat(0x0001_0000),
        i32x4(1, 1, 1, 0),
        i32x4(0, 1, 1, 1),
        u64x2_splat(1 << 32),
        u16x8_splat(1),
    ];
    for input in inputs {
        out_bool(i32x4_all_true(opaque(input)));
    }
    0
}
