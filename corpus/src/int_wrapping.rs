//@ expect: returns
//! Wrapping, checked and saturating arithmetic on 8- to 64-bit integers.
#![no_std]

mod support;
use support::{opaque, out_bool, out_i64, out_u32, out_u64};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let a: u32 = opaque(0xffff_fff0);
    let b: u32 = opaque(0x25);
    out_u32(a.wrapping_add(b));
    out_u32(a.wrapping_mul(b));
    out_bool(a.checked_add(b).is_none());
    out_u32(a.saturating_add(b));
    out_u32(a.rotate_left(7) ^ b.swap_bytes());

    let c: i64 = opaque(i64::MIN + 3);
    out_i64(c.wrapping_sub(10));
    out_i64(c.wrapping_abs());
    out_bool(c.checked_neg().is_some());
    out_u64((c as u64).leading_zeros() as u64 + (c.trailing_zeros() as u64) * 256);

    let d: i8 = opaque(-128);
    out_i64(d.wrapping_div(opaque(-1)) as i64);
    out_i64(d.wrapping_rem(opaque(-1)) as i64);

    (a as i64).wrapping_mul(c)
}
