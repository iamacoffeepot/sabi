//! `wasi_snapshot_preview1` for the runner: the calls and Wasmtime linker of `sabi-wasi`, with store artifacts
//! read from their host files ([`Stored`]).

mod stored;

pub use sabi_wasi::{Exit, Files, Node, Wasi, World, link};
pub use stored::Stored;
