//! `wasi_snapshot_preview1` for the runner: the calls of `sabi-wasi`, which team adapter's module-side library shares,
//! registered on a Wasmtime linker ([`link`]), with store artifacts read from their host files ([`Stored`]).

mod link;
mod stored;

pub use link::{Exit, link};
pub use sabi_wasi::{Files, Node, Wasi, World};
pub use stored::Stored;
