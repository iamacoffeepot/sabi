//@ expect: fails
//@ flags: -l rp_second_library_that_does_not_exist
//! Two libraries that do not exist, one named by `#[link]` and one by `-l`: native rustc reports one
//! failed link, whose note names both, and counts one error. So a link with several missing names is
//! one error diagnostic, not one for each.
#![no_std]

mod support;
use support::opaque;

#[link(name = "rp_library_that_does_not_exist")]
unsafe extern "C" {}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    opaque(7)
}
