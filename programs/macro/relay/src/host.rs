//! What the relay needs from whatever runs macro programs.
//!
//! The two calls of `contracts/proc-macro-edge.md`: start an expansion, and answer the call it is waiting on.
//! Expansions nest (`TokenStream::expand_expr` runs the expander while a macro waits), so each started expansion is
//! its own [`Session`], and a session started later finishes first.

use std::fmt;

use wasm_rustc_macro_abi::step::{MacroStep, TokensRequest};

/// One macro program, ready to be started any number of times. Each start is a fresh instance.
///
/// Shared between threads because upstream's server runs a nested client on a new thread
/// (`library/proc_macro/src/bridge/server.rs:186-223`).
pub trait MacroProgram: Send + Sync {
    /// Starts one expansion and runs it to its first step.
    fn start(&self, request: &TokensRequest) -> Result<(Box<dyn Session>, MacroStep), Fault>;
}

/// One expansion in progress. Dropping it before `Done` or `Panicked` ends the program's run.
pub trait Session {
    /// Hands the server's answer to the waiting `Call` and runs the program to its next step.
    fn answer(&mut self, buffer: &[u8]) -> Result<MacroStep, Fault>;
}

/// The run failed in a way that is not the macro's panic: a trap, a host error, a broken conversation.
#[derive(Debug)]
pub struct Fault {
    pub reason: String,
}

impl Fault {
    pub fn new(reason: impl Into<String>) -> Self {
        Fault { reason: reason.into() }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for Fault {}
