//@ expect: fails
//@ flags: -C opt-level=0
//! Overflow checks follow `-C opt-level`, so diagnostics do too: at level 0 the multiplication that
//! overflows inside a constant is E0080. The same text compiles at every other level (`opt_level_1`,
//! `opt_level_3`, `opt_level_s`, `opt_level_z`), so analyse must be handed the code generation options.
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
