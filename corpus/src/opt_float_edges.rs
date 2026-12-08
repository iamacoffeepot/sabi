//@ expect: returns
//! Exercises IEEE-754 -0.0 sign bits, NaN handling, min/max, copysign, and saturating float-to-int casts across optimizer passes.
#![no_std]

mod support;
use support::{opaque, out_f32, out_f64, out_i64, out_u32, out_u64};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let pz32 = opaque(0.0_f32);
    let nz32 = opaque(-0.0_f32);
    out_u32((pz32 + nz32).to_bits());
    out_u32((nz32 + nz32).to_bits());
    out_u32((nz32 * opaque(5.0_f32)).to_bits());
    out_u32((pz32 * opaque(-5.0_f32)).to_bits());
    out_u32(pz32.copysign(nz32).to_bits());
    out_f32(opaque(f32::NAN).min(opaque(3.5_f32)));
    out_f32(opaque(f32::NAN).max(opaque(-2.5_f32)));

    let pz64 = opaque(0.0_f64);
    let nz64 = opaque(-0.0_f64);
    out_u64((nz64 + nz64).to_bits());
    out_u64((nz64 / opaque(2.0_f64)).to_bits());
    out_f64(opaque(-1.0_f64).min(opaque(f64::NAN)));
    out_f64(opaque(42.25_f64).max(opaque(f64::NEG_INFINITY)));

    let sat_a = opaque(1.0e30_f64) as i64;
    let sat_b = opaque(-1.0e30_f64) as i64;
    let sat_c = opaque(f64::NAN) as i64;
    let sat_d = opaque(-1.5_f32) as u64;
    out_i64(sat_a);
    out_i64(sat_b);
    out_i64(sat_c);
    out_u64(sat_d);

    sat_a ^ sat_b ^ sat_c ^ (sat_d as i64)
}
