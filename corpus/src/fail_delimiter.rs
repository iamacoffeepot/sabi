//@ expect: fails
//! A parse error the parser cannot recover from: a parenthesis closed by a brace.
#![no_std]

mod support;

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let first = 1
    let second = (first + 2;
    second
}
