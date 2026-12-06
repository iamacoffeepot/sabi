//@ expect: fails
//! E0425, E0433 and E0432: an unknown function with a near miss, an unknown path, an unknown import.
#![no_std]

mod support;
use support::out_u33;

fn compute_total(value: i64) -> i64 {
    value + 1
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let total = compute_totl(4);
    missing_module::helper(total)
}
