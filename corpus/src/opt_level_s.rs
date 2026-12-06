//@ expect: returns
//@ flags: -C opt-level=s
//! The text of `opt_level_0` at level s: overflow checks are off, so the constant wraps with no
//! diagnostic and the multiplication at run time wraps too.
#![no_std]

mod support;
use support::opaque;

const fn grow(value: u8, steps: u32) -> u8 {
    let mut current = value;
    let mut step = 0;
    while step < steps {
        current = current * 2;
        step += 1;
    }
    current
}

const IN_A_CONSTANT: u8 = grow(3, 7);

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let at_run_time = grow(opaque(5u8), opaque(7u32));
    support::out_byte(IN_A_CONSTANT);
    support::out_byte(at_run_time);
    IN_A_CONSTANT as i64 + at_run_time as i64
}
