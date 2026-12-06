//@ expect: returns
//@ flags: -C target-feature=+simd128
//! 128-bit vectors moved whole through types whose layout is a vector's without being `repr(simd)`, the moves `core::simd`'s `Simd::from_array` and `Simd::load` make: a `MaybeUninit<v128>` filled by a copy and read back (`Simd::load`'s own shape), a newtype struct and a one-field union around `v128`, and an array of them, each carried through lane arithmetic (`ceil`, `floor`, `sqrt`, a multiply then an add as `mul_add`, integer and `f64` lanes). `core::simd` is unstable, so the same moves are built here from `core::arch::wasm32`.
#![no_std]

mod support;
use core::arch::wasm32::*;
use core::mem::MaybeUninit;
use support::{opaque, out_f32, out_f64, out_u32};

/// A vector in a struct of its own: not `repr(simd)`, with a vector's layout.
#[derive(Clone, Copy)]
struct Wrapped(v128);

/// A vector in a union of one field: not `repr(simd)`, with a vector's layout.
#[derive(Clone, Copy)]
union Single {
    vector: v128,
}

/// `Simd::load`: the lanes copied into an uninitialised vector, which is then read as one.
#[inline(never)]
unsafe fn load<T>(lanes: *const T) -> v128 {
    let mut tmp = MaybeUninit::<v128>::uninit();
    unsafe {
        core::ptr::copy_nonoverlapping(lanes, tmp.as_mut_ptr().cast::<T>(), 1);
        tmp.assume_init()
    }
}

/// `Simd::from_array`.
fn from_array(lanes: [f32; 4]) -> v128 {
    unsafe { load(&lanes) }
}

#[inline(never)]
fn mul_add(a: Wrapped, b: Wrapped, c: Wrapped) -> Wrapped {
    Wrapped(f32x4_add(f32x4_mul(a.0, b.0), c.0))
}

#[inline(never)]
fn pass(value: Single) -> Single {
    let copy = opaque(value);
    copy
}

#[inline(never)]
fn swap(pair: [MaybeUninit<v128>; 2]) -> [MaybeUninit<v128>; 2] {
    [pair[1], pair[0]]
}

fn out_f32x4(value: v128) {
    for lane in unsafe { core::mem::transmute::<v128, [f32; 4]>(value) } {
        out_f32(lane);
    }
}

fn out_u32x4(value: v128) {
    for lane in unsafe { core::mem::transmute::<v128, [u32; 4]>(value) } {
        out_u32(lane);
    }
}

fn out_f64x2(value: v128) {
    for lane in unsafe { core::mem::transmute::<v128, [f64; 2]>(value) } {
        out_f64(lane);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let a = from_array(opaque([1.25, -2.5, 9.0, 0.5]));
    let b = from_array(opaque([4.0, 0.25, -0.75, 16.0]));
    out_f32x4(a);
    out_f32x4(f32x4_add(a, b));
    out_f32x4(f32x4_ceil(a));
    out_f32x4(f32x4_floor(b));
    out_f32x4(f32x4_sqrt(f32x4_abs(b)));

    let fused = mul_add(Wrapped(a), opaque(Wrapped(b)), Wrapped(f32x4_splat(opaque(1.0))));
    out_f32x4(fused.0);

    let single = pass(Single { vector: f32x4_sqrt(f32x4_abs(fused.0)) });
    out_f32x4(unsafe { single.vector });

    let swapped = swap([MaybeUninit::new(a), MaybeUninit::new(b)]);
    out_f32x4(f32x4_sub(unsafe { swapped[0].assume_init() }, unsafe { swapped[1].assume_init() }));

    let ints = unsafe { load(&opaque([u32::MAX, 7, 0x8000_0000, 41])) };
    out_u32x4(i32x4_add(ints, u32x4_splat(1)));

    let wide = unsafe { load(&opaque([2.0f64, -0.0])) };
    out_f64x2(f64x2_sqrt(wide));
    out_f64x2(f64x2_ceil(f64x2_mul(wide, f64x2_splat(opaque(1.5)))));
    0
}
