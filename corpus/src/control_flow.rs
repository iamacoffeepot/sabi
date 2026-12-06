//@ expect: returns
//! Loops with labels and break values, `while let`, match guards, ranges and early returns.
#![no_std]

mod support;
use support::{opaque, out_i64, out_u32};

fn first_factor(value: u32) -> Option<u32> {
    let mut candidate = 2;
    while candidate * candidate <= value {
        if value % candidate == 0 {
            return Some(candidate);
        }
        candidate += 1;
    }
    None
}

fn collatz_steps(mut value: u64) -> u32 {
    let mut steps = 0;
    loop {
        value = match value {
            1 => break steps,
            even if even % 2 == 0 => even / 2,
            odd => odd * 3 + 1,
        };
        steps += 1;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    out_u32(collatz_steps(opaque(27)));
    out_u32(first_factor(opaque(7919)).unwrap_or(0) + first_factor(opaque(7917)).unwrap_or(0) * 10_000);

    let grid = opaque([[1i64, 2, 3], [4, -5, 6], [7, 8, 9]]);
    let mut seen = 0i64;
    let found = 'rows: {
        for (row, cells) in grid.iter().enumerate() {
            for (column, cell) in cells.iter().enumerate() {
                if *cell < 0 {
                    break 'rows Some(row * 10 + column);
                }
                seen += cell;
            }
        }
        None
    };
    out_i64(seen);
    out_u32(found.map_or(99, |position| position as u32));

    let mut stack = [0u32; 8];
    let mut depth = 0;
    for value in 1..=opaque(8u32) {
        if value % 3 == 0 {
            continue;
        }
        stack[depth] = value;
        depth += 1;
    }
    let mut popped = 0i64;
    while let Some(top) = depth.checked_sub(1) {
        depth = top;
        popped = popped * 10 + stack[top] as i64;
    }
    out_i64(popped);

    let grade = match opaque(73u8) {
        0..50 => 'f',
        score @ 50..=79 if score % 2 == 1 => 'c',
        50..=79 => 'b',
        _ => 'a',
    };
    out_u32(grade as u32);
    let label = if let Some(factor) = first_factor(opaque(91)) && factor > 5 { factor } else { 0 };
    out_u32(label);
    seen + popped
}
