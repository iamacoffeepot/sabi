//! Fill for hole 0200: the target tuple of proc macro crates under `-Z wasm-proc-macros`.
//!
//! Upstream names `wasm32-wasip2` and runs nothing. Our macro programs are `wasm32-wasip1` command modules
//! (`contracts/proc-macro-edge.md`), so that is the tuple a proc macro crate is compiled for, and the tuple its
//! metadata states.

pub(crate) const TUPLE: &str = "wasm32-wasip1";
