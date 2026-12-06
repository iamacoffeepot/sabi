//@ expect: returns
//! Proves the harness: under `--cfg rp_break` the program behaves the same but gains a warning.
#![no_std]

mod support;

#[cfg(rp_break)]
fn never_called() {}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    support::out_byte(2);
    5
}
