//@ expect: returns
//! Closures: capture by reference, by mutable reference and by move; `dyn Fn`; function pointers.
#![no_std]

mod support;
use support::{opaque, out_i64, out_u32};

fn apply_twice(function: impl Fn(i64) -> i64, value: i64) -> i64 {
    function(function(value))
}

fn call_each(functions: &[&dyn Fn(i64) -> i64], value: i64) -> i64 {
    functions.iter().map(|function| function(value)).sum()
}

fn consume(function: impl FnOnce() -> [u8; 4]) -> u32 {
    u32::from_le_bytes(function())
}

fn triple(value: i64) -> i64 {
    value * 3
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let offset = opaque(7i64);
    let add_offset = |value: i64| value + offset;
    out_i64(apply_twice(add_offset, 1));

    let mut calls = 0u32;
    let mut counted = |value: i64| {
        calls += 1;
        value * calls as i64
    };
    let first = counted(10);
    let second = counted(10);
    out_i64(first + second * 100);
    out_u32(calls);

    let bytes = opaque([1u8, 2, 3, 4]);
    out_u32(consume(move || bytes));

    let pointer: fn(i64) -> i64 = if opaque(true) { triple } else { i64::wrapping_neg };
    out_i64(pointer(14));
    let square = |value: i64| value * value;
    let total = call_each(&[&add_offset, &square, &triple, &pointer], opaque(6));
    out_i64(total);

    let make_adder = |amount: i64| move |value: i64| value + amount;
    let add_nine = make_adder(opaque(9));
    out_u32(size_of_val(&add_nine) as u32 + size_of_val(&square) as u32 * 256);
    total + add_nine(1)
}
