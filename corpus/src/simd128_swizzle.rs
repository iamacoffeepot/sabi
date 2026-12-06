//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `i8x16_swizzle` (`llvm.wasm.swizzle`): an index of 16 or more, read unsigned, selects zero; 15 is the last in range, and 128 and 255 are out of range only when read unsigned.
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
        (u8x16(0x80, 0x81, 0x7f, 0xff, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 0xfe), u8x16(0, 15, 16, 17, 31, 127, 128, 255, 1, 14, 2, 3, 0x10, 0x8f, 0xf0, 15)),
        (u8x16(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16), u8x16(15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0)),
        (u8x16_splat(0xa5), u8x16(0x0f, 0x1f, 0x2f, 0x3f, 0x4f, 0x5f, 0x6f, 0x7f, 0x8f, 0x9f, 0xaf, 0xbf, 0xcf, 0xdf, 0xef, 0xff)),
    ];
    for (a, b) in pairs {
        out_v128(i8x16_swizzle(opaque(a), opaque(b)));
    }
    0
}
