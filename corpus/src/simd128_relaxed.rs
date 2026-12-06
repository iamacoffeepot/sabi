//@ expect: returns
//@ flags: -C target-feature=+simd128,+relaxed-simd
//! Every stable function of `relaxed_simd.rs` (the 20 `llvm.wasm.relaxed.*` names), at the inputs where the relaxed-simd proposal lets an engine pick: swizzle indices 16 to 255, truncations of NaN and out of range values, multiply-adds that one rounding and two give differently, masks whose lanes are neither all ones nor all zeros, NaN and zeros of both signs, -32768 squared, and dot product operands outside 0..=127. The deterministic profile fixes each result.
#![no_std]

mod support;
use core::arch::wasm32::*;
use support::{opaque, out_bytes, out_f32, out_f64};

fn out_v128(value: v128) {
    out_bytes(&unsafe { core::mem::transmute::<v128, [u8; 16]>(value) });
}

fn out_f32x4(value: v128) {
    for lane in unsafe { core::mem::transmute::<v128, [f32; 4]>(value) } {
        out_f32(lane);
    }
}

fn out_f64x2(value: v128) {
    for lane in unsafe { core::mem::transmute::<v128, [f64; 2]>(value) } {
        out_f64(lane);
    }
}

fn swizzles() {
    let a = i8x16(10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25);
    let indices = [
        u8x16(0, 15, 16, 17, 31, 32, 127, 128, 129, 200, 255, 1, 2, 3, 64, 100),
        u8x16(15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0),
    ];
    for s in indices {
        out_v128(i8x16_relaxed_swizzle(opaque(a), opaque(s)));
    }
}

fn truncations() {
    let singles = [
        f32x4(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.5),
        f32x4(2147483648.0, -2147483904.0, 4294967296.0, 4294967040.0),
        f32x4(-0.0, 0.99, -0.99, 123456.7),
    ];
    for v in singles {
        out_v128(i32x4_relaxed_trunc_f32x4(opaque(v)));
        out_v128(u32x4_relaxed_trunc_f32x4(opaque(v)));
    }
    let doubles = [
        f64x2(f64::NAN, -1.5),
        f64x2(2147483648.0, -2147483649.0),
        f64x2(4294967296.0, 4294967295.9),
        f64x2(f64::NEG_INFINITY, f64::INFINITY),
    ];
    for v in doubles {
        out_v128(i32x4_relaxed_trunc_f64x2_zero(opaque(v)));
        out_v128(u32x4_relaxed_trunc_f64x2_zero(opaque(v)));
    }
}

fn multiply_adds() {
    // (1 + 2^-23)(1 - 2^-23) - 1 is -2^-46 with one rounding and 0 with two.
    let near_one = 1.0 + f32::EPSILON;
    let below_one = 1.0 - f32::EPSILON;
    let singles = [
        (f32x4(near_one, -near_one, f32::NAN, f32::MAX), f32x4(below_one, below_one, 1.0, 2.0), f32x4(-1.0, 1.0, 0.0, -f32::MAX)),
        (f32x4(0.0, -0.0, f32::INFINITY, 1e-30), f32x4(-0.0, -0.0, 0.0, 1e-30), f32x4(0.0, 0.0, 1.0, 1e-45)),
    ];
    for (a, b, c) in singles {
        out_f32x4(f32x4_relaxed_madd(opaque(a), opaque(b), opaque(c)));
        out_f32x4(f32x4_relaxed_nmadd(opaque(a), opaque(b), opaque(c)));
    }
    let near_one = 1.0 + f64::EPSILON;
    let below_one = 1.0 - f64::EPSILON;
    let doubles = [
        (f64x2(near_one, -near_one), f64x2(below_one, below_one), f64x2(-1.0, 1.0)),
        (f64x2(f64::MAX, 0.0), f64x2(2.0, -0.0), f64x2(-f64::MAX, 0.0)),
        (f64x2(f64::NAN, f64::INFINITY), f64x2(1.0, 0.0), f64x2(0.0, 1.0)),
    ];
    for (a, b, c) in doubles {
        out_f64x2(f64x2_relaxed_madd(opaque(a), opaque(b), opaque(c)));
        out_f64x2(f64x2_relaxed_nmadd(opaque(a), opaque(b), opaque(c)));
    }
}

fn laneselects() {
    let a = u8x16(0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa);
    let b = u8x16(0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55);
    let masks = [
        u8x16(0x80, 0x7f, 0xff, 0x00, 0x01, 0xfe, 0x80, 0x00, 0x0f, 0xf0, 0x81, 0x7e, 0xc3, 0x3c, 0xff, 0x80),
        u64x2(0xffff_ffff_ffff_ffff, 0),
    ];
    for m in masks {
        let (a, b, m) = (opaque(a), opaque(b), opaque(m));
        out_v128(i8x16_relaxed_laneselect(a, b, m));
        out_v128(u8x16_relaxed_laneselect(a, b, m));
        out_v128(i16x8_relaxed_laneselect(a, b, m));
        out_v128(u16x8_relaxed_laneselect(a, b, m));
        out_v128(i32x4_relaxed_laneselect(a, b, m));
        out_v128(u32x4_relaxed_laneselect(a, b, m));
        out_v128(i64x2_relaxed_laneselect(a, b, m));
        out_v128(u64x2_relaxed_laneselect(a, b, m));
    }
}

fn mins_and_maxes() {
    let singles = [
        (f32x4(-0.0, 0.0, f32::NAN, 1.0), f32x4(0.0, -0.0, 1.0, f32::NAN)),
        (f32x4(f32::NAN, f32::NEG_INFINITY, 2.0, -3.0), f32x4(f32::NAN, f32::INFINITY, 2.0, -4.0)),
    ];
    for (a, b) in singles {
        out_f32x4(f32x4_relaxed_min(opaque(a), opaque(b)));
        out_f32x4(f32x4_relaxed_max(opaque(a), opaque(b)));
    }
    let doubles = [
        (f64x2(-0.0, 0.0), f64x2(0.0, -0.0)),
        (f64x2(f64::NAN, 1.0), f64x2(1.0, f64::NAN)),
        (f64x2(f64::INFINITY, -7.5), f64x2(f64::NEG_INFINITY, -7.25)),
    ];
    for (a, b) in doubles {
        out_f64x2(f64x2_relaxed_min(opaque(a), opaque(b)));
        out_f64x2(f64x2_relaxed_max(opaque(a), opaque(b)));
    }
}

fn q15_multiplies() {
    let pairs = [
        (i16x8(i16::MIN, i16::MIN, i16::MAX, i16::MIN, 16384, -16384, 1, -1), i16x8(i16::MIN, i16::MAX, i16::MAX, 1, 16384, 16384, 1, 1)),
        (i16x8(12345, -12345, 0x4000, 3, i16::MIN, 0, 100, -200), i16x8(23456, 23456, 0x4000, 0x2aaa, i16::MIN, i16::MIN, 300, 400)),
    ];
    for (a, b) in pairs {
        out_v128(i16x8_relaxed_q15mulr(opaque(a), opaque(b)));
        out_v128(u16x8_relaxed_q15mulr(opaque(a), opaque(b)));
    }
}

fn dot_products() {
    // The second operand leaves 0..=127 in every pair but the last: -128 * -128 twice is 32768, past i16::MAX.
    let pairs = [
        (
            i8x16(-128, -128, -128, -128, 127, 127, -128, 127, 1, 2, 3, 4, -1, -2, 5, 6),
            i8x16(-128, -128, -128, -128, -128, -128, -1, -1, -1, -2, 100, 127, 127, 127, 7, 8),
        ),
        (
            i8x16(-128, -127, 100, -100, 0, 1, -1, 50, 60, 70, -80, -90, 10, 20, 30, 40),
            i8x16(127, 127, 64, 64, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11),
        ),
    ];
    let addends = [i32x4(0, i32::MAX, i32::MIN, -1), i32x4(7, -7, 1 << 20, 0)];
    for (a, b) in pairs {
        out_v128(i16x8_relaxed_dot_i8x16_i7x16(opaque(a), opaque(b)));
        out_v128(u16x8_relaxed_dot_i8x16_i7x16(opaque(a), opaque(b)));
        for c in addends {
            out_v128(i32x4_relaxed_dot_i8x16_i7x16_add(opaque(a), opaque(b), opaque(c)));
            out_v128(u32x4_relaxed_dot_i8x16_i7x16_add(opaque(a), opaque(b), opaque(c)));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    swizzles();
    truncations();
    multiply_adds();
    laneselects();
    mins_and_maxes();
    q15_multiplies();
    dot_products();
    0
}
