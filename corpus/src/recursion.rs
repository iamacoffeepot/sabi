//@ expect: returns
//! Recursion: direct, mutual, and through a table of function pointers.
#![no_std]

mod support;
use support::{opaque, out_bool, out_i64, out_u64};

fn ackermann(m: u64, n: u64) -> u64 {
    match (m, n) {
        (0, n) => n + 1,
        (m, 0) => ackermann(m - 1, 1),
        (m, n) => ackermann(m - 1, ackermann(m, n - 1)),
    }
}

fn is_even(value: u32) -> bool {
    value == 0 || is_odd(value - 1)
}

fn is_odd(value: u32) -> bool {
    value != 0 && is_even(value - 1)
}

fn greatest_common_divisor(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { greatest_common_divisor(b, a % b) }
}

fn evaluate(program: &[u8], position: usize, accumulator: i64) -> i64 {
    const STEPS: [fn(i64) -> i64; 4] = [|value| value + 1, |value| value * 2, |value| -value, |value| value * value];
    match program.get(position) {
        Some(step) => evaluate(program, position + 1, STEPS[(*step % 4) as usize](accumulator)),
        None => accumulator,
    }
}

fn permutations(items: &mut [u8], from: usize, checksum: &mut u64) {
    if from == items.len() {
        *checksum = checksum.wrapping_mul(31).wrapping_add(items.iter().fold(0, |total, item| total * 10 + *item as u64));
        return;
    }
    for index in from..items.len() {
        items.swap(from, index);
        permutations(items, from + 1, checksum);
        items.swap(from, index);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    out_u64(ackermann(opaque(2), opaque(3)));
    out_u64(ackermann(opaque(3), opaque(3)));
    out_bool(is_even(opaque(1000)) && is_odd(opaque(777)));
    out_u64(greatest_common_divisor(opaque(1_071_000), opaque(462_000)));
    let result = evaluate(opaque(&[0, 1, 3, 2, 0, 1, 7]), 0, 3);
    out_i64(result);
    let mut checksum = 0;
    permutations(&mut opaque([1, 2, 3, 4, 5]), 0, &mut checksum);
    out_u64(checksum);
    result
}
