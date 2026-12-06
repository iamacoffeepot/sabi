//@ expect: fails
//@ dependencies: rp_names
//! The library that cannot be found is named by a dependency, with no kind: the dependency compiles,
//! and the link of the crate that uses it fails, though that crate names no library itself. So the
//! names the libraries of a link declare must reach the link, not only the linked crate's own.
#![no_std]

mod support;
use support::opaque;

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    opaque(rp_names::seven())
}
