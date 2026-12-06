//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `f32x4_max` (`llvm.maximum.v4f32`): IEEE 754-2019 maximum: a NaN in either lane gives NaN, and -0.0 is less than +0.0, whichever operand holds it.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_f32};

fn out_f32x4(value: v128) {
    for lane in unsafe { core::mem::transmute::<v128, [f32; 4]>(value) } {
        out_f32(lane);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let pairs = [
        (f32x4(-0.0, 0.0, f32::NAN, 1.0), f32x4(0.0, -0.0, 1.0, f32::NAN)),
        (f32x4(f32::INFINITY, f32::NEG_INFINITY, f32::MIN_POSITIVE, -1e-45), f32x4(f32::NEG_INFINITY, f32::INFINITY, 1e-45, 1e-45)),
        (f32x4(f32::MAX, f32::MIN, 1.0, -0.0), f32x4(f32::MIN, f32::MAX, 2.0, -0.0)),
        (f32x4(f32::NAN, f32::NAN, 0.0, -2.0), f32x4(f32::NAN, -0.0, 0.0, -3.0)),
    ];
    for (a, b) in pairs {
        out_f32x4(f32x4_max(opaque(a), opaque(b)));
    }
    0
}
