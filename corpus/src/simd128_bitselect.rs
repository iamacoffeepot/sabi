//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `v128_bitselect` (`llvm.wasm.bitselect.v16i8`): each bit from the first operand where the mask has a one, from the second where it has a zero.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_bytes};

fn out_v128(value: v128) {
    out_bytes(&unsafe { core::mem::transmute::<v128, [u8; 16]>(value) });
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let a = opaque(u64x2(0xffff_ffff_0000_0000, 0x8000_0000_0000_0001));
    let b = opaque(u64x2(0x0123_4567_89ab_cdef, 0x7fff_ffff_ffff_fffe));
    let inputs = [
        u64x2(0, 0),
        u64x2(u64::MAX, u64::MAX),
        u64x2(0xaaaa_aaaa_aaaa_aaaa, 0x5555_5555_5555_5555),
        u64x2(0x0f0f_0f0f_0f0f_0f0f, 0x8000_0000_0000_0000),
        u64x2(1, 0xff00_0000_0000_00ff),
    ];
    for input in inputs {
        out_v128(v128_bitselect(a, b, opaque(input)));
    }
    0
}
