//@ expect: fails
//! E0308: a `&str` where a `u32` is expected, and a wrong return type.
#![no_std]

mod support;

fn double(value: u32) -> u32 {
    value * 2
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let text = "seven";
    let doubled = double(text);
    doubled
}
