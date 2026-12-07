//! `wasi_snapshot_preview1` for the runner: the calls of `wasm-rustc-wasi`, which team adapter's module-side library shares,
//! registered on a Wasmtime linker ([`link`]), with store artifacts read from their host files ([`Stored`]).

mod link;
mod stored;

pub use link::{Exit, link};
pub use stored::Stored;
pub use wasm_rustc_wasi::{Files, Node, Wasi, World};
