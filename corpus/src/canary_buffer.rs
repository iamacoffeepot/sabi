//@ expect: returns
//! Proves the harness: under `--cfg rp_break` one byte of the output buffer differs.
#![no_std]

mod support;
use support::{opaque, out_bytes};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut bytes = opaque(*b"the same on both sides");
    if cfg!(rp_break) {
        bytes[9] ^= 0x20;
    }
    out_bytes(&bytes);
    bytes.len() as i64
}
