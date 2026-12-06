//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `f64x2_min` (`llvm.minimum.v2f64`): IEEE 754-2019 minimum: a NaN in either lane gives NaN, and -0.0 is less than +0.0, whichever operand holds it.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_f64};

fn out_f64x2(value: v128) {
    for lane in unsafe { core::mem::transmute::<v128, [f64; 2]>(value) } {
        out_f64(lane);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let pairs = [
        (f64x2(-0.0, 0.0), f64x2(0.0, -0.0)),
        (f64x2(f64::NAN, 1.0), f64x2(1.0, f64::NAN)),
        (f64x2(f64::INFINITY, f64::NEG_INFINITY), f64x2(f64::NEG_INFINITY, f64::INFINITY)),
        (f64x2(f64::MIN_POSITIVE, -5e-324), f64x2(5e-324, 5e-324)),
        (f64x2(f64::MAX, f64::MIN), f64x2(f64::MIN, f64::MAX)),
        (f64x2(f64::NAN, -0.0), f64x2(f64::NAN, -0.0)),
    ];
    for (a, b) in pairs {
        out_f64x2(f64x2_min(opaque(a), opaque(b)));
    }
    0
}
