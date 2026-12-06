//@ expect: traps
//@ flags: -C opt-level=0
//! At level 0 overflow checks are on at run time too: the multiplication that wraps at the other
//! levels panics here, and a panic traps.
#![no_std]

mod support;
use support::opaque;

fn grow(value: u8, steps: u32) -> u8 {
    let mut current = value;
    let mut step = 0;
    while step < steps {
        current = current * 2;
        step += 1;
    }
    current
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    grow(opaque(5u8), opaque(7u32)) as i64
}
