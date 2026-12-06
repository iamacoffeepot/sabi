//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i16x8_q15mulr_sat` (`llvm.wasm.q15mulr.sat.signed`): `(a * b + 0x4000) >> 15`, saturated; only -32768 * -32768 leaves the range, and the rounding constant decides the lanes near a half.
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
        (i16x8(i16::MIN, i16::MIN, i16::MAX, 1, -1, -1, 16384, i16::MIN), i16x8(i16::MIN, i16::MAX, i16::MAX, 1, -1, 16385, 16384, 1)),
        (i16x8(-1, 1, -1, -1, i16::MAX, i16::MIN, 12345, -12345), i16x8(16384, 16384, 16385, 16383, i16::MIN, 0, -23456, -23456)),
    ];
    for (a, b) in pairs {
        out_v128(i16x8_q15mulr_sat(opaque(a), opaque(b)));
    }
    0
}
