//! Stands in for upstream's `rustc_driver` crate in a factory build.
//!
//! A crate written against `rustc_private` (upstream's Cranelift backend, team analyse-lower's
//! driver) says `extern crate rustc_driver;` for one reason: natively the compiler crates live in
//! the `rustc_driver` dynamic library, and naming it makes the linker use that one copy. Nothing
//! is taken from it by name. In the factory every compiler crate is an ordinary static dependency
//! and upstream's `rustc_driver` cannot be built (it is a `dylib`, which the WASM target has not),
//! so the name resolves to a crate with no items: this one, copied into the patched tree, or, in
//! a program's own crate, the crate that defines `rp_proc_macro_clients` for it (hole 0001),
//! which is the one thing a program must add to the compiler crates to link.
