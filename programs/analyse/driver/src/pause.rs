//! A compilation that returns to its caller part of the way through, and goes on later.
//!
//! Upstream's driver asks its callbacks whether to go on at two places: once the crate is expanded and resolved,
//! and once it has passed analysis. A compilation can pause at either. Pausing is upstream's own "stop" answer,
//! with everything the compiler holds kept in the program's memory in place of freed (`rustc_interface::pause`,
//! hole 0500), so the program has returned and nothing is on its stack. Going on is upstream's own code from that
//! callback onwards (`rustc_driver_impl::resume`, hole 0501), so a compilation that paused and went on does what
//! one that never paused does, in the same order.
//!
//! A compilation can pause a third time, once code generation has been started ([`Pause::CodeStarted`]). On the
//! way there the backend splits the crate into units where upstream asks it for the crate's code, and lowers
//! none of them. Whoever goes on with the compilation says where the units come from: tasks lowered them, each
//! unit in an instance of its own, or the compilation lowers them itself before it leaves the global context.
//!
//! Only a program pauses: the pieces that reach into the compiler exist when it is built as one (`--cfg rp_fills`).
//! Built otherwise, a compilation never pauses.

use rustc_driver_impl::Compilation;
use rustc_middle::ty::TyCtxt;

/// A place a compilation can pause at: a callback of upstream's driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    /// The crate is parsed, expanded and resolved, and lowered to HIR. Nothing has been checked.
    AfterExpansion,
    /// The crate passed analysis. Nothing has been handed to the backend.
    AfterAnalysis,
    /// Code generation has been started: upstream has done everything it does inside the global context, the
    /// crate's metadata is encoded, and the backend has split the crate into units and lowered none.
    CodeStarted,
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
                // Lowering a crate to HIR makes definitions and expansions, and what tells two like expansions
                // apart is the order they were made in. Upstream lowers an item when something first asks for
                // it, and the first thing its analysis asks for is every item of the crate, in the crate's
                // order. A compilation kept after expansion is given to instances that would each ask for
                // something else first, so the crate is lowered here, as the analysis is about to lower it:
                // every instance then holds the definitions and expansions the whole compilation has.
                if reached == Pause::AfterExpansion {
                    tcx.ensure_done().hir_crate_items(());
                }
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
    use rustc_interface::Linker;
    use wasm_rustc_analyse_lower::units;
    use wasm_rustc_contracts::{Ref, UnitIr};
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
        at: At,
    }

    /// Where a compilation is paused, with what going on from there needs.
    enum At {
        /// At a callback of upstream's driver.
        Callback(Callback),
        /// With code generation started: the crate's linker, which upstream's driver holds at that point.
        CodeStarted(HeldLinker),
    }

    /// The crate's linker, held across a pause.
    struct HeldLinker(Linker);

    // SAFETY: upstream's linker holds what the backend handed it and the dependency graph, neither of which may
    // cross threads, and a paused compilation is kept in a static, which asks that it could. A program has the
    // one thread it was started on (the target has no other, and the compiler is built to run on the calling
    // thread), so the value is made, kept and used on that thread and never reaches another.
    unsafe impl Send for HeldLinker {}

    /// Compiles one crate up to `pause`, or to its end when the compilation ends before it gets there: an option
    /// that stops the compiler early, or a session that cannot be kept.
    ///
    /// # Errors
    ///
    /// Those of [`compile::compile`].
    pub fn compile_until(request: Request, make_backend: MakeBackend, pause: Pause) -> Result<Reached, ProgramError> {
        // Upstream's driver holds the crate's linker inside its own call once code generation is started, so that
        // pause is reached by going on from the callback before it.
        let first = match pause {
            Pause::AfterExpansion => Pause::AfterExpansion,
            Pause::AfterAnalysis | Pause::CodeStarted => Pause::AfterAnalysis,
        };
        let underway = Underway::begin(&request);
        let sink = underway.sink.clone();
        let run = panic::AssertUnwindSafe(|| compile::run(request, make_backend, sink, Pauses::at(first)));
        match reached(underway, panic::catch_unwind(run), first)? {
            Reached::Paused(paused) if pause == Pause::CodeStarted => paused.resume_until(pause),
            reached => Ok(reached),
        }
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

        /// Whether the compilation is paused with code generation started and its units owed: the backend was
        /// asked for the crate's code and lowered nothing.
        #[must_use]
        pub fn owes_units(&self) -> bool {
            matches!(self.at, At::CodeStarted(_)) && self.underway.sink.units_owed()
        }

        /// The name of every unit the compilation owes, ascending: none when it owes none.
        #[must_use]
        pub fn owed_units(&self) -> Vec<String> {
            if !self.owes_units() {
                return Vec::new();
            }
            rustc_interface::pause::enter(|_, tcx| units::names(tcx))
        }

        /// How many bytes of diagnostics the compilation has emitted so far.
        #[must_use]
        pub fn diagnostics_bytes(&self) -> usize {
            self.underway.buffer.bytes_so_far()
        }

        /// Hands the compilation its units as tasks lowered them, ascending by name: it lists them and lowers
        /// none when it goes on. For a compilation that owes its units.
        pub fn take_units_by_tasks(&self, units: Vec<Ref<UnitIr>>) {
            self.underway.sink.set_units_by_tasks(units);
        }

        /// Goes on up to `pause`, or to the end when the compilation does not meet it: `pause` is not after the
        /// one this is at, or the compilation ends first.
        ///
        /// # Errors
        ///
        /// Those of [`compile::compile`].
        pub fn resume_until(self, pause: Pause) -> Result<Reached, ProgramError> {
            // Code generation is started from a callback's pause; from anywhere else the compilation goes on as
            // it would to any pause.
            let starts_code_from = match (&self.at, pause) {
                (At::Callback(from), Pause::CodeStarted) => Some(*from),
                _ => None,
            };
            let Some(from) = starts_code_from else {
                let (underway, ended) = self.go_on(Pauses::at(pause));
                return reached(underway, ended, pause);
            };

            let Self { underway, .. } = self;
            underway.sink.leave_units_to_others();
            let mut hooks = Hooks::past_configuration(underway.sink.clone(), Pauses::never());
            let started = panic::AssertUnwindSafe(|| resume::resume_until_code_started(from, &mut hooks));
            match panic::catch_unwind(started) {
                Ok(Some(linker)) => Ok(Reached::Paused(Self { underway, at: At::CodeStarted(HeldLinker(linker)) })),
                Ok(None) => underway.conclude(Ok(())).map(Reached::End),
                Err(payload) => underway.conclude(Err(payload)).map(Reached::End),
            }
        }

        fn go_on(self, pauses: Pauses) -> (Underway, thread::Result<()>) {
            let Self { underway, at } = self;
            let sink = underway.sink.clone();
            let ended = match at {
                At::Callback(from) => {
                    let mut hooks = Hooks::past_configuration(sink, pauses);
                    panic::catch_unwind(panic::AssertUnwindSafe(|| resume::resume(from, &mut hooks)))
                }
                // The units a backend left to others and nobody handed over are lowered here, by the function the
                // backend lowers them with, before the global context is left.
                At::CodeStarted(HeldLinker(linker)) => panic::catch_unwind(panic::AssertUnwindSafe(|| {
                    resume::finish_code(linker, |tcx| {
                        if sink.lowers_owed_units() {
                            for unit in units::all(tcx) {
                                sink.push_unit(unit);
                            }
                        }
                    });
                })),
            };
            (underway, ended)
        }
    }

    /// What a compiler that returned as `ended` says, having been asked to pause at `pause`, amounts to. Whether it
    /// paused is the compiler's own word: the callback may never have been reached.
    fn reached(underway: Underway, ended: thread::Result<()>, pause: Pause) -> Result<Reached, ProgramError> {
        let at = match pause {
            Pause::AfterExpansion => Callback::AfterExpansion,
            Pause::AfterAnalysis | Pause::CodeStarted => Callback::AfterAnalysis,
        };
        if rustc_interface::pause::is_paused() {
            return Ok(Reached::Paused(Paused { underway, at: At::Callback(at) }));
        }
        underway.conclude(ended).map(Reached::End)
    }
}
