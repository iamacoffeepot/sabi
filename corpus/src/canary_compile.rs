//@ expect: returns
//! Proves the harness: under `--cfg rp_break` the program does not compile where it otherwise does.
#![no_std]

mod support;

#[cfg(rp_break)]
compile_error!("broken on purpose by --cfg rp_break");

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    support::out_byte(1);
    0
}
