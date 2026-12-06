//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `v128_any_true` (`llvm.wasm.anytrue.v16i8`): true when any bit of the vector is set, whichever lane holds it.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_bool};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let inputs = [
        u8x16_splat(0),
        u8x16(0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x80),
        u8x16(1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
        u8x16_splat(0xff),
        u64x2(0, 1 << 63),
        u64x2(0x100, 0),
    ];
    for input in inputs {
        out_bool(v128_any_true(opaque(input)));
    }
    0
}
