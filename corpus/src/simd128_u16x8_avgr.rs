//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `u16x8_avgr` (`llvm.wasm.avgr.unsigned.v8i16`): `(a + b + 1) / 2` of lanes read unsigned, with no overflow at 65535 + 65535.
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
        (u16x8(0, 0, 65535, 65535, 65534, 32768, 1, 12345), u16x8(0, 65535, 65535, 0, 65535, 32767, 2, 12346)),
        (u16x8_splat(0x8000), u16x8_splat(0x7fff)),
    ];
    for (a, b) in pairs {
        out_v128(u16x8_avgr(opaque(a), opaque(b)));
    }
    0
}
