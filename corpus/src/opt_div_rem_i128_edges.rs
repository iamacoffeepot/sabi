//@ expect: returns
//! Exercises i64/u64/i128/u128 div/rem, shifts, rotates, and loop-invariant zero-guarded division that must never hoist above its guard.
#![no_std]

mod support;
use support::{opaque, out_i64, out_u64};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let nums = [opaque(i64::MIN), opaque(-97), opaque(0), opaque(123_456_789), opaque(i64::MAX)];
    let dens = [opaque(0_i64), opaque(-1), opaque(7), opaque(-13)];

    let mut acc = 0_i64;
    for &n in &nums {
        for &d in &dens {
            if d != 0 {
                let q = n.wrapping_div(d);
                let r = n.wrapping_rem(d);
                acc = acc.wrapping_add(q ^ r);
            } else {
                acc = acc.wrapping_add(1);
            }
        }
    }
    out_i64(acc);

    let big_a: i128 = ((opaque(i64::MIN) as i128) << 64) | (opaque(0x1234_5678_9abc_def0_u64) as i128);
    let big_b: i128 = opaque(-1_i64) as i128;
    let big_q = big_a.wrapping_div(big_b);
    let big_r = big_a.wrapping_rem(opaque(97_i64) as i128);
    out_u64(big_q as u64);
    out_u64((big_q >> 64) as u64);
    out_i64(big_r as i64);

    let wide: u128 = ((opaque(0xfedc_ba98_7654_3210_u64) as u128) << 64) | (opaque(0x0123_4567_89ab_cdef_u64) as u128);
    let rot = wide.rotate_left(opaque(29_u32)) ^ (wide >> opaque(65_u32));
    out_u64(rot as u64);
    out_u64((rot >> 64) as u64);

    acc ^ (rot as i64)
}
