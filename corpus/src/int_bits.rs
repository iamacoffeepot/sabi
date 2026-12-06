//@ expect: returns
//! Shifts, bit counting, powers and overflowing operations.
#![no_std]

mod support;
use support::{opaque, out_bool, out_i64, out_u32, out_u64};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let x: u64 = opaque(0x8000_0000_0000_00f1);
    out_u64(x >> opaque(4u32));
    out_i64((x as i64) >> opaque(4u32));
    out_u64(x.wrapping_shl(opaque(68)));
    out_u32(x.count_ones() + x.trailing_ones() * 100 + x.leading_ones() * 10_000);
    out_u64(x.reverse_bits());
    out_u64(opaque(3u64).pow(opaque(40)));
    out_u64(opaque(3u64).wrapping_pow(opaque(41)));

    let (sum, carried) = x.overflowing_add(opaque(x));
    out_u64(sum);
    out_bool(carried);
    let (product, overflowed) = opaque(i32::MAX).overflowing_mul(opaque(3));
    out_i64(product as i64);
    out_bool(overflowed);

    out_u32(opaque(1000u32).isqrt());
    out_u32(opaque(1u32 << 20).ilog2() + opaque(99_999u32).ilog10());
    out_i64(opaque(-17i64).rem_euclid(opaque(5)));
    out_i64(opaque(-17i64).div_euclid(opaque(5)));
    out_u64(opaque(48u64).abs_diff(opaque(100)));
    (x.rotate_right(opaque(13)) ^ x.swap_bytes()) as i64
}
