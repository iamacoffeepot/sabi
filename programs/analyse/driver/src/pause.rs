//! A compilation that returns to its caller part of the way through, and goes on later.
//!
//! Upstream's driver asks its callbacks whether to go on at two places: once the crate is expanded and resolved,
//! and once it has passed analysis. A compilation can pause at either. Pausing is upstream's own "stop" answer,
//! with everything the compiler holds kept in the program's memory in place of freed (`rustc_interface::pause`,
//! hole 0500), so the program has returned and nothing is on its stack. Going on is upstream's own code from that
//! callback onwards (`rustc_driver_impl::resume`, hole 0501), so a compilation that paused and went on does what
//! one that never paused does, in the same order.
//!
//! Only a program pauses: the pieces that reach into the compiler exist when it is built as one (`--cfg rp_fills`).
//! Built otherwise, a compilation never pauses.

use rustc_driver_impl::Compilation;
use rustc_middle::ty::TyCtxt;

/// A place a compilation can pause at: a callback of upstream's driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    /// The crate is parsed, expanded and resolved. Nothing has been lowered or checked.
    AfterExpansion,
    /// The crate passed analysis. Nothing has been handed to the backend.
    AfterAnalysis,
}

/// Where a compilation pauses, when it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pauses(Plan);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    Never,
    #[cfg(rp_fills)]
    At(Pause),
}

impl Pauses {
    /// A compilation that goes to its end.
    #[must_use]
    pub const fn never() -> Self {
        Self(Plan::Never)
    }

    /// A compilation that pauses when it reaches `pause`.
    #[cfg(rp_fills)]
    #[must_use]
    pub const fn at(pause: Pause) -> Self {
        Self(Plan::At(pause))
    }

    /// The answer to upstream's callback at `reached`: stop, with the compilation kept, where this pauses, and go
    /// on everywhere else.
    ///
    /// A session with an incremental directory never pauses: its global context refers to the incremental session,
    /// which upstream hands on by value and the pause does not keep.
    #[cfg_attr(not(rp_fills), allow(unused_variables, clippy::unused_self))]
    pub(crate) fn answer(self, reached: Pause, tcx: TyCtxt<'_>) -> Compilation {
        #[cfg(rp_fills)]
        {
            let asked = self.0 == Plan::At(reached);
            let keepable = tcx.sess.opts.incremental.is_none();
            if asked && keepable {
                rustc_interface::pause::request();
                return Compilation::Stop;
            }
        }
        Compilation::Continue
    }
}

#[cfg(rp_fills)]
pub use paused::{Paused, Reached, compile_until};

#[cfg(rp_fills)]
mod paused {
    use std::{panic, thread};

    use rustc_driver_impl::resume::{self, Callback};
    use wasm_rustc_program::ProgramError;

    use super::{Pause, Pauses};
    use crate::backend::MakeBackend;
    use crate::compile::{self, Hooks, Outcome, Underway};
    use crate::request::Request;

    /// How far a compilation got before it returned.
    pub enum Reached {
        /// Its end: the outcome is what a compilation that never paused gives.
        End(Outcome),
        /// The pause it was asked for.
        Paused(Paused),
    }

    /// A compilation that paused. Everything the compiler holds is in the program's memory; this is what the
    /// driver holds beside it.
    pub struct Paused {
        underway: Underway,
        at: Pause,
    }

    /// Compiles one crate up to `pause`, or to its end when the compilation ends before it gets there: an option
    /// that stops the compiler early, or a session that cannot be kept.
    ///
    /// # Errors
    ///
    /// Those of [`compile::compile`].
    pub fn compile_until(request: Request, make_backend: MakeBackend, pause: Pause) -> Result<Reached, ProgramError> {
        let underway = Underway::begin(&request);
        let sink = underway.sink.clone();
        let run = panic::AssertUnwindSafe(|| compile::run(request, make_backend, sink, Pauses::at(pause)));
        reached(underway, panic::catch_unwind(run), pause)
    }

    impl Paused {
        /// Goes on to the end.
        ///
        /// # Errors
        ///
        /// Those of [`compile::compile`].
        pub fn resume(self) -> Result<Outcome, ProgramError> {
            let (underway, ended) = self.go_on(Pauses::never());
            underway.conclude(ended)
        }

        /// Goes on up to `pause`, or to the end when the compilation does not meet it: `pause` is not after the
        /// one this is at, or the compilation ends first.
        ///
        /// # Errors
        ///
        /// Those of [`compile::compile`].
        pub fn resume_until(self, pause: Pause) -> Result<Reached, ProgramError> {
            let (underway, ended) = self.go_on(Pauses::at(pause));
            reached(underway, ended, pause)
        }

        fn go_on(self, pauses: Pauses) -> (Underway, thread::Result<()>) {
            let Self { underway, at } = self;
            let from = match at {
                Pause::AfterExpansion => Callback::AfterExpansion,
                Pause::AfterAnalysis => Callback::AfterAnalysis,
            };

            let mut hooks = Hooks::past_configuration(underway.sink.clone(), pauses);
            let ended = panic::catch_unwind(panic::AssertUnwindSafe(|| resume::resume(from, &mut hooks)));
            (underway, ended)
        }
    }

    /// What a compiler that returned as `ended` says, having been asked to pause at `pause`, amounts to. Whether it
    /// paused is the compiler's own word: the callback may never have been reached.
    fn reached(underway: Underway, ended: thread::Result<()>, pause: Pause) -> Result<Reached, ProgramError> {
        if rustc_interface::pause::is_paused() {
            return Ok(Reached::Paused(Paused { underway, at: pause }));
        }
        underway.conclude(ended).map(Reached::End)
    }
}
