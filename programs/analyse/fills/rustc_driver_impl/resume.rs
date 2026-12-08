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

use std::sync::atomic::{AtomicBool, Ordering};

use rustc_interface::{Linker, passes, pause};
use rustc_middle::ty::TyCtxt;

use crate::{Callbacks, continue_after_analysis, continue_after_expansion, continue_with_analysis, link};

/// A place in `run_compiler` that a compilation can pause at: one of its two late callbacks, or between them
/// with the crate's items checked and no body checked (hole 0502).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callback {
    AfterExpansion,
    ItemsChecked,
    AfterAnalysis,
}

/// Whether the compilation was asked to pause with its items checked.
static PAUSES_WITH_ITEMS_CHECKED: AtomicBool = AtomicBool::new(false);

/// Asks the compilation to pause with its items checked: once it has done what its analysis does before it
/// checks any body, and before it checks one. A compilation with an incremental session is never paused, and
/// goes on.
pub fn pause_with_items_checked() {
    PAUSES_WITH_ITEMS_CHECKED.store(true, Ordering::Relaxed);
}

/// Where `continue_after_expansion` is about to analyse the crate: whether the compilation pauses there. One
/// asked to checks its items by the function its analysis checks them with, and is kept.
pub(crate) fn pauses_with_items_checked(tcx: TyCtxt<'_>) -> bool {
    let asked = PAUSES_WITH_ITEMS_CHECKED.swap(false, Ordering::Relaxed);
    let keepable = tcx.sess.opts.incremental.is_none();
    if !asked || !keepable {
        return false;
    }

    passes::check_items(tcx);
    pause::note_items_checked();
    pause::request();
    true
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
            Callback::ItemsChecked => continue_with_analysis(compiler, tcx, callbacks),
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
                Callback::ItemsChecked => continue_with_analysis(compiler, tcx, callbacks),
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
