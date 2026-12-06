//@ expect: returns
//! Casts between floats and integers: saturation, NaN to zero, rounding to nearest.
#![no_std]

mod support;
use support::{opaque, out_f32, out_f64, out_i64, out_u32, out_u64};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    out_i64(opaque(1e30f64) as i64);
    out_i64(opaque(-1e30f64) as i64);
    out_i64(opaque(f64::NAN) as i64);
    out_i64(opaque(-3.99f64) as i64);
    out_u64(opaque(-3.99f64) as u64);
    out_u32(opaque(300.7f32) as u8 as u32);
    out_u32(opaque(-1.0f32) as u8 as u32);
    out_i64(opaque(f32::INFINITY) as i32 as i64);
    out_i64(opaque(1e20f64) as i128 as i64);

    out_f64(opaque(u64::MAX) as f64);
    out_f64(opaque(i64::MIN) as f64);
    out_f32(opaque(16_777_217i32) as f32);
    out_f32(opaque(u128::MAX) as f32);
    out_f32(opaque(1e40f64) as f32);
    out_f32(opaque(0.1f64) as f32);
    out_f64(opaque(0.1f32) as f64);
    out_f64(f64::from_bits(opaque(0x7ff0_0000_0000_0001)));
    opaque(9.007_199_254_740_993e15f64) as i64
}
