//! A library crate of the corpus program `fail_link_library_named_by_dependency`.
#![no_std]

#[link(name = "rp_library_that_does_not_exist")]
unsafe extern "C" {}

pub fn seven() -> i64 {
    7
}
