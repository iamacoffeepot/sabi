//! Trial (team macro-interp): a macro program run by an interpreter that is linked into analyse.
//!
//! `sabi-macro-relay` is written against two small traits and knows nothing of what runs a macro program.
//! `rp-macro-hosted` gives it team harness's hosts, which run the program outside analyse: a process natively, the
//! runner's `rp_macro_host` imports for an analyse that is a module. This crate is a third host, which runs the
//! program inside analyse, so that analyse as a module imports nothing beyond preview 1 and can load where a
//! program may call out to nothing. The macro program is then an input artifact that analyse reads, not a program
//! the runtime runs.
//!
//! Nothing of the compiler is restated: the compiler's own server answers every bridge call, exactly as with the
//! other hosts. What is new is only where the macro program's instructions are executed.
//!
//! - [`pipes`]: the program's standard input and output, as byte queues in this process.
//! - [`preview1`]: `wasi_snapshot_preview1` for the interpreted program, answered by team harness's `sabi-wasi`.
//! - [`instance`]: one instance of a program, run until it waits for input or stops.
//! - [`session`]: the relay's two traits over an instance, with the conversation's rules from `rp-macro-host`.
//! - [`stored`]: a macro program's bytes, from what analyse can read.
//! - [`loader`]: from the library the crate locator found to the clients the compiler's loader is given.
//!
//! - [`lowered`]: a macro program built to unwind, rewritten without exception handling, which the interpreter
//!   lacks; a program built to abort (`programs/macro/guest/src/panics.rs`) is run as it is.

mod framing;
mod host_device;
mod instance;
pub mod loader;
pub mod lowered;
mod pipes;
mod preview1;
pub mod session;
mod stored;
