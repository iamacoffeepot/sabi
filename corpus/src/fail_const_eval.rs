//@ expect: fails
//! E0080 during constant evaluation, found after type checking succeeds: an index past the end, always;
//! and an overflowing multiplication, which is an error only when overflow checks are on. They follow
//! `-C opt-level`, so the diagnostics of this program depend on a code generation option.
#![no_std]

mod support;

const fn grow(value: u8, steps: u32) -> u8 {
    let mut current = value;
    let mut step = 0;
    while step < steps {
        current = current * 2;
        step += 1;
    }
    current
}

const TOO_BIG: u8 = grow(3, 7);
static TABLE: [u8; 2] = [1, 2];
const PAST_THE_END: u8 = TABLE[5];

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    TOO_BIG as i64 + PAST_THE_END as i64
}
