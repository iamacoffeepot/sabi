//! Continues a compilation that paused at one of the driver's callbacks, when the compiler is built as a program
//! (`--cfg rp_fills`).
//!
//! `run_compiler` is three nested bodies: the compiler's (`interface::run_compiler`), the global context's
//! (`create_and_enter_global_ctxt`), and inside that the crate's passes, cut at each callback into a function of
//! its own (`continue_after_expansion`, `continue_after_analysis`). A paused compilation left all three by their
//! ordinary returns with everything kept (`rustc_interface::pause`). Going on is the same nesting entered again
//! from the kept state: the same functions, from the callback that paused, so no step of upstream's is restated
//! here.

use rustc_interface::pause;

use crate::{Callbacks, continue_after_analysis, continue_after_expansion, link};

/// A callback of `run_compiler` that a compilation can pause at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callback {
    AfterExpansion,
    AfterAnalysis,
}

/// Goes on with the compilation that paused at `from`, as `run_compiler` goes on when that callback says to
/// continue. `callbacks` is asked what `run_compiler` would still ask: a compilation that paused after expansion
/// meets its `after_analysis`, and may pause again there.
///
/// It ends as `run_compiler` ends: with a panic when the crate has errors.
pub fn resume(from: Callback, callbacks: &mut (dyn Callbacks + Send)) {
    pause::resume(|compiler| {
        let linker = pause::enter_to_end(|tcx| match from {
            Callback::AfterExpansion => continue_after_expansion(compiler, tcx, callbacks),
            Callback::AfterAnalysis => continue_after_analysis(compiler, tcx),
        });

        // A compilation with an incremental session is never paused (`pause::request`).
        link(compiler, (linker, None));
    });
}
