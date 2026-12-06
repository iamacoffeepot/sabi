//! Stands in for `run_in_thread_with_globals` in `rustc_interface/src/util.rs` when the compiler
//! is built as a program (`--cfg rp_fills`).
//!
//! Upstream starts one thread for the compiler's body, to choose its stack size and to keep the
//! session globals off the main thread. A program has one thread, so the body runs on the calling
//! thread and the size upstream would pass to the thread builder is ignored. The stack is the
//! caller's: for a WASM module the one it was linked with, and for a native build of a program
//! whatever thread its driver calls the compiler from, which the driver must make deep enough.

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
    rustc_span::create_session_globals_then(edition, extra_symbols, Some(sm_inputs), || {
        f(CurrentGcx::new())
    })
}
