//@ expect: returns
//! Float arithmetic, comparisons, infinities and NaN. A NaN is compared only as "is NaN".
#![no_std]

mod support;
use support::{opaque, out_bool, out_f32, out_f64};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let a: f64 = opaque(1.5e300);
    let b: f64 = opaque(-2.25e-10);
    out_f64(a + b);
    out_f64(a * b);
    out_f64(a / b);
    out_f64(a * a);
    out_f64(b / opaque(0.0));
    out_f64(opaque(0.0f64) / opaque(0.0));
    out_f64(opaque(f64::INFINITY) - opaque(f64::INFINITY));
    out_f64(-opaque(0.0f64));
    out_f64(opaque(0.1f64) + opaque(0.2));
    out_f64(a.max(b).min(opaque(7.0)));
    out_f64(b.abs());
    out_f64(opaque(5.5f64).clamp(-1.0, 1.0));

    let c: f32 = opaque(16_777_216.0);
    out_f32(c + opaque(1.0));
    out_f32(opaque(1.0f32) / opaque(3.0));
    out_f32(opaque(f32::MAX) * opaque(2.0));
    out_f32(opaque(f32::MIN_POSITIVE) / opaque(4.0));

    let nan = opaque(f64::NAN);
    out_bool(nan == nan);
    out_bool(nan < a);
    out_bool(a > b);
    out_bool(opaque(0.0f64) == -opaque(0.0f64));
    out_bool(a.total_cmp(&nan).is_lt());
    out_bool(b.is_sign_negative() && a.is_finite() && !a.is_nan());
    (a.to_bits() ^ b.to_bits()) as i64
}
