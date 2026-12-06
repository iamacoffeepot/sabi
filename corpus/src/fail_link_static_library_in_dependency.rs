//@ expect: fails
//@ dependencies: rp_bundles
//! A library crate names a `static` library that does not exist. Such a library rides inside the
//! library crate, so rustc looks for it when it builds that crate: the dependency itself fails, with
//! rustc's own error and no linker, and the crate that uses it is never compiled.
#![no_std]

mod support;
use support::opaque;

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    opaque(rp_bundles::seven())
}
