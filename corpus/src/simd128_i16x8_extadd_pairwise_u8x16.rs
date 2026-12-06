//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i16x8_extadd_pairwise_u8x16` (`llvm.wasm.extadd.pairwise.unsigned.v8i16`): lanes 2i and 2i + 1, extended unsigned to twice their width, added; the sums at the lane minimum and maximum need the wider lane.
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
        u8x16(255, 255, 0, 255, 128, 128, 1, 0, 0, 0, 127, 129, 200, 100, 254, 1),
        u8x16_splat(0x80),
    ];
    for input in inputs {
        out_v128(i16x8_extadd_pairwise_u8x16(opaque(input)));
    }
    0
}
