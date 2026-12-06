//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i32x4_extadd_pairwise_u16x8` (`llvm.wasm.extadd.pairwise.unsigned.v4i32`): lanes 2i and 2i + 1, extended unsigned to twice their width, added; the sums at the lane minimum and maximum need the wider lane.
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
        u16x8(65535, 65535, 0, 65535, 32768, 32768, 1, 0),
        u16x8_splat(0x8000),
    ];
    for input in inputs {
        out_v128(i32x4_extadd_pairwise_u16x8(opaque(input)));
    }
    0
}
