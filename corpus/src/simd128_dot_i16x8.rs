//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i32x4_dot_i16x8` (`llvm.wasm.dot`): lane i is `a[2i] * b[2i] + a[2i + 1] * b[2i + 1]` in 32 bits, wrapping: two products of -32768 * -32768 sum to 2^31, which wraps to i32::MIN.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_bytes};

fn out_v128(value: v128) {
    out_bytes(&unsafe { core::mem::transmute::<v128, [u8; 16]>(value) });
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let pairs = [
        (i16x8(i16::MIN, i16::MIN, i16::MAX, i16::MAX, i16::MIN, i16::MAX, -1, 1), i16x8(i16::MIN, i16::MIN, i16::MAX, i16::MAX, i16::MAX, i16::MIN, 1, -1)),
        (i16x8(3, 4, -5, 6, 0, i16::MAX, 100, -200), i16x8(7, -8, 9, 10, i16::MIN, 0, 300, 400)),
    ];
    for (a, b) in pairs {
        out_v128(i32x4_dot_i16x8(opaque(a), opaque(b)));
    }
    0
}
