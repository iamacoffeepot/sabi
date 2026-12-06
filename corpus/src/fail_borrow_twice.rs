//@ expect: fails
//! E0499 and E0502: two mutable borrows alive at once, then a shared borrow during a mutable one.
#![no_std]

mod support;

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut values = [1i64, 2, 3];
    let first = &mut values;
    let second = &mut values;
    first[0] = 10;
    second[1] = 20;
    let total = &mut values[2];
    let length = values.len();
    *total += length as i64;
    values[2]
}
