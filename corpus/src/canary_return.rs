//@ expect: returns
//! Proves the harness: under `--cfg rp_break` the return value differs.
#![no_std]

mod support;
use support::opaque;

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let step = if cfg!(rp_break) { 2 } else { 1 };
    opaque(1000i64) + step
}
