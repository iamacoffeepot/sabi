//@ expect: returns
//! Arrays: nested arrays, a matrix product, array comparisons, `map`, and moving arrays by value.
#![no_std]

mod support;
use support::{opaque, out_bool, out_i64, out_u32};

type Matrix = [[i64; 3]; 3];

fn multiply(left: &Matrix, right: &Matrix) -> Matrix {
    let mut product = [[0; 3]; 3];
    for row in 0..3 {
        for column in 0..3 {
            for inner in 0..3 {
                product[row][column] += left[row][inner] * right[inner][column];
            }
        }
    }
    product
}

fn trace(matrix: Matrix) -> i64 {
    (0..3).map(|index| matrix[index][index]).sum()
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let base: Matrix = opaque([[1, 2, 0], [0, 1, 3], [4, 0, 1]]);
    let mut power = base;
    for _ in 0..opaque(5) {
        power = multiply(&power, &base);
    }
    for row in &power {
        for cell in row {
            out_i64(*cell);
        }
    }
    out_i64(trace(power));
    out_bool(power > base && base == opaque(base));

    let doubled = opaque([1u8, 2, 3, 250]).map(|value| value.wrapping_mul(2) as u32);
    out_u32(doubled.iter().sum());
    let mut large = [0u32; 200];
    for (index, slot) in large.iter_mut().enumerate() {
        *slot = (index as u32).wrapping_mul(2_654_435_761);
    }
    let copy = opaque(large);
    large[opaque(100usize)] = 0;
    out_u32(copy[100] ^ copy[199] ^ large[100] ^ large[1]);
    let [first, .., last] = doubled;
    out_u32(first * 1000 + last);
    trace(power)
}
