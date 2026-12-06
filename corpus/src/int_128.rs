//@ expect: returns
//! 128-bit integers: multiply, divide, remainder and shifts, which call into compiler-builtins.
#![no_std]

mod support;
use support::{opaque, out_bool, out_i128, out_u128, out_u32};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let a: u128 = opaque(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
    let b: u128 = opaque(0x1_0000_0001_0000_0003);
    out_u128(a.wrapping_mul(b));
    out_u128(a / b);
    out_u128(a % b);
    out_u128(a << opaque(77u32));
    out_u128(a >> opaque(65u32));
    out_u32(a.leading_zeros() + a.count_ones() * 1000);
    out_bool(a.checked_mul(b).is_none());

    let c: i128 = opaque(-170_141_183_460_469_231_731_687_303_715_884_105_000);
    let d: i128 = opaque(-12_345_678_901_234_567_890);
    out_i128(c / d);
    out_i128(c % d);
    out_i128(c >> opaque(100u32));
    out_i128(d.wrapping_mul(d).wrapping_mul(d));
    out_i128((opaque(u64::MAX) as i128) * (opaque(i64::MIN) as i128));

    ((a ^ (c as u128)) >> 64) as i64
}
