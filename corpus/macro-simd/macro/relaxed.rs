//! The relaxed SIMD half of `rp_simd_macro`, compiled by native rustc for wasm32 with `+simd128,+relaxed-simd` into
//! an object the macro program links (`tools/macro-simd-verify.sh`). The pipeline lowers relaxed intrinsics lane by
//! lane, so only an object LLVM compiles puts the relaxed instructions themselves in front of the interpreter.

#![no_std]

use core::arch::wasm32::*;

/// The operands, in this order: the bytes `a` and `b` of both dot products and of the lane select, the `i32x4`
/// addend `c`, the swizzle's indices, the two `i16x8` operands of `q15mulr`, the lane select's mask, the three
/// `f32x4` operands of `madd` and `nmadd`, and the `f32x4` the truncations take.
pub const INPUTS: usize = 11;
/// The results, in this order: `i32x4.relaxed_dot_i8x16_i7x16_add_s`, `i16x8.relaxed_dot_i8x16_i7x16_s`,
/// `i8x16.relaxed_swizzle`, `i16x8.relaxed_q15mulr_s`, `i8x16.relaxed_laneselect`, `f32x4.relaxed_madd`,
/// `f32x4.relaxed_nmadd`, `i32x4.relaxed_trunc_f32x4_s`, `i32x4.relaxed_trunc_f32x4_u`.
pub const OUTPUTS: usize = 9;

/// Each relaxed instruction above on `inputs`, written to `outputs`. The operands arrive through memory, so that
/// LLVM cannot fold them and every instruction runs in the interpreter.
///
/// # Safety
///
/// `inputs` points to `INPUTS` and `outputs` to `OUTPUTS` 16-byte values, at any alignment.
#[unsafe(no_mangle)]
#[target_feature(enable = "simd128,relaxed-simd")]
pub unsafe extern "C" fn rp_relaxed_lanes(inputs: *const v128, outputs: *mut v128) {
    // SAFETY: the caller passes `INPUTS` values.
    let [a, b, c, indices, q15_a, q15_b, mask, fa, fb, fc, floats] = unsafe { inputs.cast::<[v128; INPUTS]>().read_unaligned() };
    let results: [v128; OUTPUTS] = [
        i32x4_relaxed_dot_i8x16_i7x16_add(a, b, c),
        i16x8_relaxed_dot_i8x16_i7x16(a, b),
        i8x16_relaxed_swizzle(a, indices),
        i16x8_relaxed_q15mulr(q15_a, q15_b),
        i8x16_relaxed_laneselect(a, b, mask),
        f32x4_relaxed_madd(fa, fb, fc),
        f32x4_relaxed_nmadd(fa, fb, fc),
        i32x4_relaxed_trunc_f32x4(floats),
        u32x4_relaxed_trunc_f32x4(floats),
    ];
    // SAFETY: the caller passes room for `OUTPUTS` values.
    unsafe { outputs.cast::<[v128; OUTPUTS]>().write_unaligned(results) };
}
