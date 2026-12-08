//@ expect: returns
//! Exercises loop bounds folding, counted fills, remainder/masked indexing, and interior mutability across loop bounds.
#![no_std]

mod support;
use core::cell::Cell;
use support::{opaque, out_i64, out_u32, out_u64};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut table = [0_u32; 16];
    let fill_val = opaque(0x1357_9bdf_u32);
    for slot in &mut table {
        *slot = fill_val;
    }

    let mut acc = 0_u64;
    let count = opaque(37_usize);
    for i in 0..count {
        let masked = table[i & 15];
        let rem = table[i % table.len()];
        table[i & 15] = masked.wrapping_add((i as u32).wrapping_mul(17)) ^ rem.rotate_left(3);
        acc = acc.wrapping_add(table[i % table.len()] as u64);
    }

    let cell = Cell::new(opaque(7_i32));
    let mut cell_sum = 0_i64;
    for step in 0..opaque(12_i32) {
        let cur = cell.get();
        let next = if cur < opaque(20) { cur + step } else { cur - 3 };
        cell.set(next);
        cell_sum += cell.get() as i64;
    }

    let bytes = [opaque(0xaa_u8); 32];
    let mut byte_sum = 0_u32;
    for idx in 0..bytes.len() {
        byte_sum = byte_sum.wrapping_add(bytes[idx] as u32);
    }

    out_u64(acc);
    out_i64(cell_sum);
    out_u32(byte_sum);
    (acc as i64) ^ cell_sum ^ (byte_sum as i64)
}
