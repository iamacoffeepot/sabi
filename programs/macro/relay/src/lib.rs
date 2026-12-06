//! Analyse's side of the proc macro edge.
//!
//! The compiler runs a proc macro by calling a `proc_macro::bridge::client::Client`, a bare function pointer that
//! natively points into the macro's dynamic library. This crate hands out functions to make such clients from
//! (`wasm_rustc_macro_abi::mirror::clients_as`; it names no `proc_macro` crate itself, since analyse links the compiler's
//! copy and tests link the sysroot's): each one
//! starts a macro program, forwards every bridge call the program makes to the compiler's server byte for byte,
//! and returns the program's output buffer. The compiler's server, handle store and diagnostics are untouched.
//!
//! - [`slots`]: the fixed table of clients and which program each one stands for.
//! - [`conversation`]: one expansion, from the compiler's `BridgeConfig` to the output buffer.
//! - [`environment`]: the compiler's environment, which a macro program is started with.
//! - [`host`]: what the relay needs from whatever runs macro programs.
//! - [`process`]: a host that runs the Wasmtime command line, for a native analyse.
//! - [`loader`]: the answer to the compiler's loader, from a library path to client functions.
//!
//! The design is in `docs/proc-macro-bridge.md`, section 5.

mod conversation;
mod environment;
pub mod host;
pub mod slots;
