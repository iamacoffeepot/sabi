//@ expect: returns
//! Iterator adaptors: map, filter, zip, chain, rev, step_by, scan, take_while, flat_map and fold.
#![no_std]

mod support;
use support::{opaque, out_bool, out_i64, out_u32, out_u64};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let limit = opaque(40u64);
    let even_squares: u64 = (1..=limit).filter(|value| value % 2 == 0).map(|value| value * value).sum();
    out_u64(even_squares);

    let left = opaque([4i64, -9, 2, 7, 7]);
    let right = opaque([1i64, 1, -5, 3]);
    let zipped: i64 = left.iter().zip(right.iter()).map(|(a, b)| a * b).sum();
    out_i64(zipped);
    let chained = left.iter().chain(right.iter()).rev().step_by(2).fold(0i64, |total, value| total * 3 + value);
    out_i64(chained);

    out_u32(left.iter().position(|value| *value == 7).unwrap_or(99) as u32);
    out_i64(*left.iter().max().unwrap() - *right.iter().min_by_key(|value| value.abs()).unwrap());
    out_bool(left.iter().any(|value| *value < 0) && !right.iter().all(|value| *value > 0));

    let running = left.iter().scan(0i64, |total, value| {
        *total += value;
        Some(*total)
    });
    let below = running.take_while(|total| *total < 10).count();
    out_u32(below as u32);

    let pairs = (0..opaque(4u32)).flat_map(|row| (0..row).map(move |column| row * 10 + column));
    out_u32(pairs.clone().count() as u32);
    out_u32(pairs.last().unwrap_or(0));
    let mut peekable = left.iter().skip(1).peekable();
    let mut runs = 0i64;
    while let Some(value) = peekable.next() {
        if peekable.peek() == Some(&value) {
            runs += 1;
        }
    }
    even_squares as i64 + zipped + runs
}
