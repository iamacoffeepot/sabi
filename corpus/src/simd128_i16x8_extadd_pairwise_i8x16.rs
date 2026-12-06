//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i16x8_extadd_pairwise_i8x16` (`llvm.wasm.extadd.pairwise.signed.v8i16`): lanes 2i and 2i + 1, extended signed to twice their width, added; the sums at the lane minimum and maximum need the wider lane.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_bytes};

fn out_v128(value: v128) {
    out_bytes(&unsafe { core::mem::transmute::<v128, [u8; 16]>(value) });
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let inputs = [
        i8x16(-128, -128, 127, 127, -128, 127, -1, 1, 0, 0, -1, -1, 100, 27, -100, -28),
        u8x16_splat(0xff),
    ];
    for input in inputs {
        out_v128(i16x8_extadd_pairwise_i8x16(opaque(input)));
    }
    0
}
