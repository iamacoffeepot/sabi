//@ expect: returns
//! Slices: sorting, searching, windows, chunks, splitting and copying.
#![no_std]

mod support;
use support::{opaque, out_bool, out_bytes, out_i64, out_u32};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut values = opaque([29u8, 3, 17, 255, 0, 88, 41, 3, 120, 64]);
    values.sort_unstable();
    out_bytes(&values);
    out_bool(values.binary_search(&88).is_ok());
    out_u32(values.binary_search(&50).unwrap_or_else(|missing| missing) as u32);

    let rising = values.windows(2).filter(|pair| pair[0] < pair[1]).count();
    out_u32(rising as u32);
    for chunk in values.chunks(3) {
        out_u32(chunk.iter().map(|value| *value as u32).sum());
    }

    let (low, high) = values.split_at_mut(5);
    low.reverse();
    high.rotate_left(2);
    low[..2].copy_from_slice(&high[3..]);
    out_bytes(&values);
    out_bool(values.starts_with(&[64, 88]) || values.contains(&255));

    let empty: &[u8] = &values[opaque(4)..opaque(4)];
    out_bool(empty.is_empty() && empty.first().is_none());
    let total: i64 = values.iter().rev().enumerate().map(|(index, value)| index as i64 * *value as i64).sum();
    out_i64(total);
    total
}
