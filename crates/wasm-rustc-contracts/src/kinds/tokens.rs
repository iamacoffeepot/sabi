//! The two ends of a proc macro expansion, and the steps between them (draft; `contracts/proc-macro-edge.md`).

use crate::artifact::plain_kind;
use crate::kinds::options::{EnvironmentVariable, environment_rule};
use crate::plain::{plain_enum, plain_struct};
use alloc::string::String;
use alloc::vec::Vec;

plain_struct! {
    /// One expansion asked of a proc macro program.
    pub struct TokensRequest {
        /// Position in the program's declaration table, which is the position in the crate metadata's macro list.
        pub macro_index: u32,
        /// As `BridgeConfig.force_show_panics`: the program also prints the panic on standard error.
        pub force_show_panics: bool,
        /// The bridge's input buffer, unchanged.
        pub buffer: Vec<u8>,
        /// The environment of the compiler's process at the call, which natively the macro shares: what a macro's own
        /// `std::env::var` sees. Sorted by the bytes of the name, no name twice.
        pub environment: Vec<EnvironmentVariable>,
    }
}

plain_kind!(TokensRequest, "wasm_rustc.tokens.request.v1", |request| environment_rule(&request.environment));

plain_struct! {
    /// What an expansion produced.
    pub struct TokensReply {
        /// The bridge's output buffer, unchanged.
        pub buffer: Vec<u8>,
    }
}

plain_kind!(TokensReply, "wasm_rustc.tokens.reply.v1");

plain_enum! {
    /// One frame a proc macro program writes: plain data, not an artifact.
    pub enum MacroStep {
        /// A bridge call for the server to answer.
        Call = 0 {
            /// The call, in the bridge's own buffer encoding.
            buffer: Vec<u8>,
        },
        /// The expansion finished.
        Done = 1 {
            /// What it produced.
            reply: TokensReply,
        },
        /// The macro panicked, which the compiler reports as a diagnostic.
        Panicked = 2 {
            /// The panic's message when its payload was a string; none is rustc's `PanicMessage::Unknown`.
            message: Option<String>,
        },
    }
}

/// The eight bytes that begin every frame on a proc macro program's standard input and output: escape, `rpmf`, zero,
/// the frame format's version, line feed. Text a macro prints cannot begin with them by accident.
pub const MACRO_FRAME_MARKER: [u8; 8] = [0x1b, 0x72, 0x70, 0x6d, 0x66, 0x00, 0x01, 0x0a];

/// One frame: the marker, the payload's length as a little-endian `u32`, then the payload.
///
/// # Panics
///
/// When the payload is 4 GiB or longer, which no bridge buffer is.
#[must_use]
pub fn macro_frame(payload: &[u8]) -> Vec<u8> {
    let len_bytes = u32::try_from(payload.len()).expect("a frame's payload is shorter than 4 GiB");
    let mut frame = Vec::with_capacity(MACRO_FRAME_MARKER.len() + 4 + payload.len());
    frame.extend_from_slice(&MACRO_FRAME_MARKER);
    frame.extend_from_slice(&len_bytes.to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}
