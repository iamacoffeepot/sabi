//! What the two ends of the proc macro edge share.
//!
//! - [`mirror`]: `#[repr(C)]` copies of the four types the bridge passes by C ABI, so code outside the `proc_macro`
//!   crate can hold a client's raw buffers.
//! - [`frame`]: how one message is delimited on a byte stream.
//! - [`step`]: `TokensRequest` and `MacroStep`, re-exported from team harness's contract crate.
//! - [`wire`]: the few values of the bridge's own buffer encoding that this edge has to write itself.
//!
//! The design is in `docs/proc-macro-bridge.md`.

pub mod frame;
pub mod mirror;
pub mod step;
pub mod wire;
