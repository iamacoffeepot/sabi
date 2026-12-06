//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `f64x2_nearest` (`llvm.nearbyint.v2f64`): round to nearest, ties to even, keeping the sign of zero; NaN and the infinities pass through.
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
    let inputs = [
        f64x2(2.5, -2.5),
        f64x2(0.5, -0.5),
        f64x2(4503599627370495.5, -4503599627370495.5),
        f64x2(f64::NAN, f64::INFINITY),
        f64x2(-0.0, f64::MAX),
        f64x2(1.5, 0.49999999999999994),
        f64x2(f64::MIN, 5e-324),
    ];
    for input in inputs {
        out_f64x2(f64x2_nearest(opaque(input)));
    }
    0
}
