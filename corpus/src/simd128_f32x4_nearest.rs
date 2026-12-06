//@ expect: returns
//@ flags: -C target-feature=+simd128
//! `f32x4_nearest` (`llvm.nearbyint.v4f32`): round to nearest, ties to even, keeping the sign of zero; NaN and the infinities pass through.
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
    let inputs = [
        f32x4(2.5, 3.5, -2.5, -0.5),
        f32x4(0.5, 1.5, -0.0, 8388607.5),
        f32x4(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30),
        f32x4(-1.5, 0.49999997, 1e-45, f32::MAX),
        f32x4(f32::MIN, -0.49999997, 4194303.5, -4194304.5),
    ];
    for input in inputs {
        out_f32x4(f32x4_nearest(opaque(input)));
    }
    0
}
