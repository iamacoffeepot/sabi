//! Stands in for `run_in_thread_with_globals` in `rustc_interface/src/util.rs` when the compiler
//! is built as a program (`--cfg rp_fills`).
//!
//! Upstream starts one thread for the compiler's body, to choose its stack size and to keep the
//! session globals off the main thread. A program has one thread, so the body runs on the calling
//! thread and the size upstream would pass to the thread builder is ignored. The stack is the
//! caller's: for a WASM module the one it was linked with, and for a native build of a program
//! whatever thread its driver calls the compiler from, which the driver must make deep enough.
//!
//! The session globals are made on the heap, where upstream's `create_session_globals_then` makes them on the
//! stack, so that a compilation that pauses can keep them (`pause.rs`). One that does not pause frees them here,
//! where upstream's go out of scope.

use rustc_middle::ty::CurrentGcx;
use rustc_span::edition::Edition;
use rustc_span::source_map::SourceMapInputs;

pub(crate) fn run_in_thread_with_globals<F: FnOnce(CurrentGcx) -> R + Send, R: Send>(
    _thread_stack_size: usize,
    edition: Edition,
    sm_inputs: SourceMapInputs,
    extra_symbols: &[&'static str],
    f: F,
) -> R {
    let globals = Box::new(rustc_span::SessionGlobals::new(edition, extra_symbols, Some(sm_inputs)));
    let result = rustc_span::set_session_globals_then(&globals, || f(CurrentGcx::new()));
    crate::pause::keep_session_globals(globals);
    result
}
