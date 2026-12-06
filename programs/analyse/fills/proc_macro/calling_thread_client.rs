//! Stands in for the cross-thread branch of `MaybeCrossThread::run_bridge_and_client` in
//! `library/proc_macro/src/bridge/server.rs` when the compiler is built as a program
//! (`--cfg rp_fills`).
//!
//! Upstream runs a proc macro client on a new thread in two cases: when
//! `-Z proc-macro-execution-strategy=cross-thread` asks for it, and when a client is already
//! running on this thread (a macro called `TokenStream::expand_expr` and the expander met another
//! proc macro), because a native client keeps its bridge and its symbol table in thread-local
//! state that cannot be entered twice. A program has one thread and its clients are relay
//! functions (hole 0001): each expansion's client state lives in its own macro program instance
//! and nothing of it is thread-local in the compiler. So the client runs on the calling thread,
//! as upstream's same-thread branch does, without the guard whose assertion forbids nesting.
//!
//! This is sound only for such clients. A build that loads native proc macro libraries must not
//! select it.

use super::{Dispatcher, Server};
use crate::bridge::{BridgeConfig, Buffer};

pub(super) fn run_client_on_calling_thread(
    dispatcher: &mut Dispatcher<impl Server>,
    input: Buffer,
    run_client: extern "C" fn(BridgeConfig<'_>) -> Buffer,
    force_show_panics: bool,
) -> Buffer {
    let mut dispatch = |buffer| dispatcher.dispatch(buffer);

    run_client(BridgeConfig { input, dispatch: (&mut dispatch).into(), force_show_panics })
}
