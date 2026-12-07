//! Continues a compilation that paused at one of the driver's callbacks, when the compiler is built as a program
//! (`--cfg rp_fills`).
//!
//! `run_compiler` is three nested bodies: the compiler's (`interface::run_compiler`), the global context's
//! (`create_and_enter_global_ctxt`), and inside that the crate's passes, cut at each callback into a function of
//! its own (`continue_after_expansion`, `continue_after_analysis`). A paused compilation left all three by their
//! ordinary returns with everything kept (`rustc_interface::pause`). Going on is the same nesting entered again
//! from the kept state: the same functions, from the callback that paused, so no step of upstream's is restated
//! here.
//!
//! A compilation can pause a third time, once code generation has been started: `continue_after_analysis` has
//! returned the crate's linker, and the global context has not been left yet ([`resume_until_code_started`]). A
//! backend that lowers nothing when it is asked for the crate's code leaves the lowering to whoever holds that
//! paused compilation, and it goes on as `run_compiler` does from there: it leaves the context and links
//! ([`finish_code`]).

use rustc_interface::{Linker, pause};
use rustc_middle::ty::TyCtxt;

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

/// Goes on with the compilation that paused at `from` as [`resume`] does, and pauses it once code generation has
/// been started: the crate's linker, which the caller keeps and hands to [`finish_code`]. None when the
/// compilation ended before it started code generation (an option that stops it earlier), as [`resume`] ends it,
/// or paused at a callback.
pub fn resume_until_code_started(from: Callback, callbacks: &mut (dyn Callbacks + Send)) -> Option<Linker> {
    pause::resume(|compiler| {
        let linker = pause::enter_to_end(|tcx| {
            let linker = match from {
                Callback::AfterExpansion => continue_after_expansion(compiler, tcx, callbacks),
                Callback::AfterAnalysis => continue_after_analysis(compiler, tcx),
            };
            if linker.is_some() {
                pause::request();
            }
            linker
        });

        let code_started = linker.is_some();
        if !code_started {
            link(compiler, (None, None));
        }
        linker
    })
}

/// Goes on with the compilation that paused once code generation was started, to its end: `before_leaving` runs
/// inside the global context, where the crate's code can still be lowered, and then the context is left and the
/// crate linked, as `run_compiler` does once `continue_after_analysis` has returned.
pub fn finish_code(linker: Linker, before_leaving: impl for<'tcx> FnOnce(TyCtxt<'tcx>)) {
    pause::resume(|compiler| {
        pause::enter_to_end(before_leaving);
        link(compiler, (Some(linker), None));
    });
}
