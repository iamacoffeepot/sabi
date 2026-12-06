//! A library crate of the corpus program `fail_link_static_library_in_dependency`.
#![no_std]

#[link(name = "rp_static_library_that_does_not_exist", kind = "static")]
unsafe extern "C" {}

pub fn seven() -> i64 {
    7
}
