//@ expect: returns
//@ flags: -C target-feature=+simd128
//! Exercises a real-world SIMD128 byte scanner + lane-wise hash accumulator with unaligned tail handling.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_bytes, out_u32, out_u64};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut buf = [0_u8; 75];
    let seed = opaque(0x3b_u8);
    for (idx, slot) in buf.iter_mut().enumerate() {
        let v = (idx as u8).wrapping_mul(29).wrapping_add(seed);
        *slot = if idx % 11 == 5 { b':' } else { v };
    }

    let needle = u8x16_splat(opaque(b':'));
    let mut hits = 0_u32;
    let mut pos_sum = 0_u64;
    let mut hash_vec = u32x4(0x9e37_79b9, 0x85eb_ca6b, 0xc2b2_ae35, 0x27d4_eb2f);
    let mul_vec = u32x4_splat(0x0100_0193);

    let chunks = buf.len() / 16;
    for chunk in 0..chunks {
        let base = chunk * 16;
        let v = unsafe { v128_load(buf.as_ptr().add(base).cast::<v128>()) };
        let eq = u8x16_eq(v, needle);
        let mut mask = i8x16_bitmask(eq) as u32;
        while mask != 0 {
            let lane = mask.trailing_zeros() as usize;
            hits += 1;
            pos_sum += (base + lane) as u64;
            mask &= mask - 1;
        }
        let mixed = i8x16_shuffle::<3, 0, 1, 2, 7, 4, 5, 6, 11, 8, 9, 10, 15, 12, 13, 14>(v, hash_vec);
        hash_vec = i32x4_mul(v128_xor(hash_vec, mixed), mul_vec);
        hash_vec = i32x4_add(hash_vec, v128_andnot(v, needle));
    }

    for idx in (chunks * 16)..buf.len() {
        if buf[idx] == opaque(b':') {
            hits += 1;
            pos_sum += idx as u64;
        }
    }

    let hash_bytes: [u8; 16] = unsafe { core::mem::transmute(hash_vec) };
    out_u32(hits);
    out_u64(pos_sum);
    out_bytes(&hash_bytes);

    let lo = u64::from_le_bytes([
        hash_bytes[0], hash_bytes[1], hash_bytes[2], hash_bytes[3],
        hash_bytes[4], hash_bytes[5], hash_bytes[6], hash_bytes[7],
    ]);
    (lo as i64) ^ (pos_sum as i64) ^ (hits as i64)
}
