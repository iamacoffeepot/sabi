//@ expect: fails
//! The link fails for a library, not for a symbol: the crate names a library with `#[link]` that does
//! not exist, and uses nothing from it. So the library names a crate declares must reach the link, and a
//! link that cannot find one must fail, whether or not a symbol is missing.
#![no_std]

mod support;
use support::opaque;

#[link(name = "rp_library_that_does_not_exist")]
unsafe extern "C" {}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    opaque(7)
}
