//@ expect: fails
//! Parse errors the parser recovers from: a missing semicolon and a missing comma between fields.
#![no_std]

mod support;

struct Pair {
    left: u8
    right: u8,
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let first = 1
    let pair = Pair { left: first, right: 2 };
    (pair.left + pair.right) as i64
}
