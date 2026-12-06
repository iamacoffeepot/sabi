//! A proc macro that computes its expansion with simd128 and relaxed SIMD lanes when it runs as a wasm32 macro
//! program (in the in-guest interpreter), and with the same arithmetic lane by lane when native rustc loads it (the
//! reference). `lanes!()` expands to four constants; the user program prints them, and the two sides must print the
//! same.
//!
//! The pipeline's emit does not yet compile simd128 code to vector instructions (it lowers the intrinsics lane by
//! lane), so `compute` alone may run no SIMD instruction in the interpreter. `CHARS` makes sure some do: counting
//! the characters of a string of 32 bytes or more runs core's `do_count_chars`, which the unwinding sysroot compiles
//! with simd128 to vector code, and which the macro program calls rather than inlines. For the same reason the
//! relaxed instructions come from `relaxed.rs`, an object native rustc compiles with relaxed-simd and the macro
//! program links: `RELAXED` is each relaxed instruction at inputs where the proposal lets implementations differ, and
//! must be the deterministic profile's result, which the reference computes.

extern crate proc_macro;

use proc_macro::TokenStream;

const LEFT: [i8; 16] = [-128, -100, -64, -1, 0, 1, 2, 3, 50, 64, 100, 120, 127, 126, -7, 9];
const RIGHT: [i8; 16] = [-1, -100, 64, 1, 127, 127, -3, 4, 50, 64, 27, 10, 127, -128, 7, -9];
const FLOATS: [f32; 4] = [1.5, -2.25, 9.0, 0.125];

/// The relaxed operands (`relaxed.rs` names their order). Lanes 0 to 3 of both dot products' bytes are all -128:
/// exactly summed, as the deterministic profile does, the first `i32` lane is 65536; summed in pairs of 16 bits first
/// it would be -65536.
const DOT_A: [i8; 16] = [-128, -128, -128, -128, 127, -128, 5, -7, -128, 127, 1, 2, 100, -100, -1, 0];
const DOT_B: [i8; 16] = [-128, -128, -128, -128, -128, 127, -9, 3, -128, -128, 127, 127, 99, 99, -128, 64];
const DOT_C: [i32; 4] = [0, 1, -1, i32::MAX];
const SWIZZLE: [u8; 16] = [0, 15, 16, 31, 127, 128, 255, 3, 7, 17, 64, 1, 200, 2, 4, 5];
const Q15_A: [i16; 8] = [-32768, -32768, 32767, 1000, -1, 0, 16384, -16384];
const Q15_B: [i16; 8] = [-32768, 32767, 32767, 1000, -1, 5, 16384, 16384];
const MASK: [u8; 16] = [0x0f, 0xf0, 0x00, 0xff, 0x80, 0x7f, 0x55, 0xaa, 0x01, 0xfe, 0x00, 0xff, 0x3c, 0xc3, 0x81, 0x18];
/// `1 + 2^-12` squared, less one: fused it keeps the `2^-24` that a rounded product loses.
const MADD_A: [f32; 4] = [1.000_244_140_625, 1.5, -2.0, 3.0];
const MADD_B: [f32; 4] = [1.000_244_140_625, 2.0, 0.5, 1.0e-8];
const MADD_C: [f32; 4] = [-1.0, 0.25, 1.0, 1.0];
const TRUNC: [f32; 4] = [f32::NAN, 3.0e9, -3.0e9, -1.5];

#[proc_macro]
pub fn lanes(_input: TokenStream) -> TokenStream {
    let (bytes, floats) = compute();
    let bytes: Vec<String> = bytes.iter().map(i8::to_string).collect();
    let floats: Vec<String> = floats.iter().map(|value| format!("{:#010x}", value.to_bits())).collect();
    let constants = format!("pub const LANES: [i8; 16] = [{}]; pub const FLOAT_BITS: [u32; 4] = [{}];", bytes.join(", "), floats.join(", "));
    let relaxed: Vec<String> = relaxed().iter().map(|words| format!("[{}]", words.map(|word| format!("{word:#010x}")).join(", "))).collect();
    let text = constants.repeat(3) + "ä€𝄞 lanes, floats and the rest";
    format!("{constants} pub const RELAXED: [[u32; 4]; 9] = [{}]; pub const CHARS: [usize; 2] = [{}, {}];", relaxed.join(", "), text.len(), text.chars().count())
        .parse()
        .expect("the expansion is Rust")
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

/// The four little-endian words of 16 bytes.
fn words(bytes: impl IntoIterator<Item = u8>) -> [u32; 4] {
    let bytes: Vec<u8> = bytes.into_iter().collect();
    core::array::from_fn(|word| u32::from_le_bytes([bytes[4 * word], bytes[4 * word + 1], bytes[4 * word + 2], bytes[4 * word + 3]]))
}

/// Each relaxed instruction of `relaxed.rs`, run by the interpreter.
#[cfg(target_arch = "wasm32")]
fn relaxed() -> [[u32; 4]; 9] {
    unsafe extern "C" {
        fn rp_relaxed_lanes(inputs: *const [u8; 16], outputs: *mut [u8; 16]);
    }

    let inputs: [[u8; 16]; 11] = [
        DOT_A.map(|byte| byte as u8),
        DOT_B.map(|byte| byte as u8),
        bytes(DOT_C.iter().flat_map(|word| word.to_le_bytes())),
        SWIZZLE,
        bytes(Q15_A.iter().flat_map(|half| half.to_le_bytes())),
        bytes(Q15_B.iter().flat_map(|half| half.to_le_bytes())),
        MASK,
        bytes(MADD_A.iter().flat_map(|value| value.to_le_bytes())),
        bytes(MADD_B.iter().flat_map(|value| value.to_le_bytes())),
        bytes(MADD_C.iter().flat_map(|value| value.to_le_bytes())),
        bytes(TRUNC.iter().flat_map(|value| value.to_le_bytes())),
    ];
    let mut outputs = [[0_u8; 16]; 9];
    // SAFETY: 11 inputs and room for 9 outputs, as `rp_relaxed_lanes` takes them.
    unsafe { rp_relaxed_lanes(inputs.as_ptr(), outputs.as_mut_ptr()) };
    outputs.map(words)
}

#[cfg(target_arch = "wasm32")]
fn bytes(from: impl Iterator<Item = u8>) -> [u8; 16] {
    let from: Vec<u8> = from.collect();
    core::array::from_fn(|at| from[at])
}

/// The deterministic profile's result of each relaxed instruction of `relaxed.rs`, lane by lane.
#[cfg(not(target_arch = "wasm32"))]
fn relaxed() -> [[u32; 4]; 9] {
    let dot_add: [i32; 4] = core::array::from_fn(|lane| {
        let exact: i32 = (4 * lane..4 * lane + 4).map(|at| i32::from(DOT_A[at]) * i32::from(DOT_B[at])).sum();
        exact.wrapping_add(DOT_C[lane])
    });
    let dot: [i16; 8] = core::array::from_fn(|lane| {
        let product = |at: usize| i16::from(DOT_A[at]) * i16::from(DOT_B[at]);
        product(2 * lane).wrapping_add(product(2 * lane + 1))
    });
    let swizzle: [i8; 16] = SWIZZLE.map(|index| DOT_A.get(usize::from(index)).copied().unwrap_or(0));
    let q15: [i16; 8] = core::array::from_fn(|lane| {
        let rounded = (i32::from(Q15_A[lane]) * i32::from(Q15_B[lane]) + 0x4000) >> 15;
        i16::try_from(rounded).unwrap_or(i16::MAX)
    });
    let select: [u8; 16] = core::array::from_fn(|lane| (DOT_A[lane] as u8 & MASK[lane]) | (DOT_B[lane] as u8 & !MASK[lane]));
    let madd: [f32; 4] = core::array::from_fn(|lane| MADD_A[lane].mul_add(MADD_B[lane], MADD_C[lane]));
    let nmadd: [f32; 4] = core::array::from_fn(|lane| (-MADD_A[lane]).mul_add(MADD_B[lane], MADD_C[lane]));
    // `as` saturates and takes NaN to 0, as the deterministic truncations do.
    let trunc_signed = TRUNC.map(|value| value as i32);
    let trunc_unsigned = TRUNC.map(|value| value as u32);

    [
        words(dot_add.iter().flat_map(|word| word.to_le_bytes())),
        words(dot.iter().flat_map(|half| half.to_le_bytes())),
        words(swizzle.iter().flat_map(|byte| byte.to_le_bytes())),
        words(q15.iter().flat_map(|half| half.to_le_bytes())),
        words(select),
        words(madd.iter().flat_map(|value| value.to_le_bytes())),
        words(nmadd.iter().flat_map(|value| value.to_le_bytes())),
        words(trunc_signed.iter().flat_map(|word| word.to_le_bytes())),
        words(trunc_unsigned.iter().flat_map(|word| word.to_le_bytes())),
    ]
}
