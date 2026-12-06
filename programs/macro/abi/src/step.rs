//! The ends and the steps of one expansion: team harness's contract types (`rp.tokens.request.v3`, `MacroStep`,
//! `contracts/README.md`), under the path this crate's users already name. Nothing here is ours: a change of the
//! contract reaches the guest and the relay by a rebuild, with no byte written by hand on this side.

pub use wasm_rustc_contracts::{
    DecodeError, EnvironmentVariable, MacroStep, TokensReply, TokensRequest, frame, from_plain, to_plain, unframe,
};
