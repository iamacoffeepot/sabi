//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `u8x16_avgr` (`llvm.wasm.avgr.unsigned.v16i8`): `(a + b + 1) / 2` of lanes read unsigned, with no overflow at 255 + 255.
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
        (u8x16(0, 0, 255, 255, 254, 128, 1, 0, 127, 200, 3, 9, 255, 100, 0, 77), u8x16(0, 255, 255, 0, 255, 127, 2, 1, 128, 201, 4, 8, 254, 100, 1, 78)),
        (u8x16_splat(0x80), u8x16_splat(0x7f)),
    ];
    for (a, b) in pairs {
        out_v128(u8x16_avgr(opaque(a), opaque(b)));
    }
    0
}
