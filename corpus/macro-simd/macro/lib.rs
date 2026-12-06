//! A proc macro that computes its expansion with simd128 lanes when it runs as a wasm32 macro program (in the
//! in-guest interpreter), and with the same arithmetic lane by lane when native rustc loads it (the reference).
//! `lanes!()` expands to three constants; the user program prints them, and the two sides must print the same.
//!
//! The pipeline's emit does not yet compile simd128 code to vector instructions (it lowers the intrinsics lane by
//! lane), so `compute` alone may run no SIMD instruction in the interpreter. `CHARS` makes sure some do: counting
//! the characters of a string of 32 bytes or more runs core's `do_count_chars`, which the unwinding sysroot compiles
//! with simd128 to vector code, and which the macro program calls rather than inlines.

extern crate proc_macro;

use proc_macro::TokenStream;

const LEFT: [i8; 16] = [-128, -100, -64, -1, 0, 1, 2, 3, 50, 64, 100, 120, 127, 126, -7, 9];
const RIGHT: [i8; 16] = [-1, -100, 64, 1, 127, 127, -3, 4, 50, 64, 27, 10, 127, -128, 7, -9];
const FLOATS: [f32; 4] = [1.5, -2.25, 9.0, 0.125];

#[proc_macro]
pub fn lanes(_input: TokenStream) -> TokenStream {
    let (bytes, floats) = compute();
    let bytes: Vec<String> = bytes.iter().map(i8::to_string).collect();
    let floats: Vec<String> = floats.iter().map(|value| format!("{:#010x}", value.to_bits())).collect();
    let constants = format!("pub const LANES: [i8; 16] = [{}]; pub const FLOAT_BITS: [u32; 4] = [{}];", bytes.join(", "), floats.join(", "));
    let text = constants.repeat(3) + "ä€𝄞 lanes, floats and the rest";
    format!("{constants} pub const CHARS: [usize; 2] = [{}, {}];", text.len(), text.chars().count()).parse().expect("the expansion is Rust")
}

/// Wrapping add, saturating add, their lane-wise minimum, the lanes reversed, then xor `0x55`; and for the floats
/// `sqrt(x * x + x)` lane by lane: finite inputs and
/// correctly rounded operations, so no NaN and one answer on every IEEE host.
#[cfg(target_arch = "wasm32")]
#[target_feature(enable = "simd128")]
fn compute() -> ([i8; 16], [f32; 4]) {
    use core::arch::wasm32::*;

    // SAFETY: `v128` and the arrays are 16 bytes of plain data.
    let (left, right, floats) =
        unsafe { (core::mem::transmute::<[i8; 16], v128>(LEFT), core::mem::transmute::<[i8; 16], v128>(RIGHT), core::mem::transmute::<[f32; 4], v128>(FLOATS)) };
    let low = i8x16_min(i8x16_add(left, right), i8x16_add_sat(left, right));
    let reversed = i8x16_shuffle::<15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0>(low, low);
    let bytes = v128_xor(reversed, i8x16_splat(0x55));
    let floats = f32x4_sqrt(f32x4_add(f32x4_mul(floats, floats), floats));

    // SAFETY: as above.
    unsafe { (core::mem::transmute::<v128, [i8; 16]>(bytes), core::mem::transmute::<v128, [f32; 4]>(floats)) }
}

#[cfg(not(target_arch = "wasm32"))]
fn compute() -> ([i8; 16], [f32; 4]) {
    let low: Vec<i8> = (0..16).map(|lane| LEFT[lane].wrapping_add(RIGHT[lane]).min(LEFT[lane].saturating_add(RIGHT[lane]))).collect();
    let bytes = core::array::from_fn(|lane| low[15 - lane] ^ 0x55);
    let floats = FLOATS.map(|value| (value * value + value).sqrt());
    (bytes, floats)
}
