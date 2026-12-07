//! A run taken in parts: the program returns to the runner part of the way through its work, with nothing on its
//! stack, and the runner calls it again to go on.
//!
//! A program that can be taken in parts exports two entries beside its `main`. [`RUN_UNTIL`] starts the run and
//! takes the number of the pause to stop at; [`RESUME_UNTIL`] goes on with it and takes the number of the next
//! pause, or [`TO_THE_END`]. Each answers [`FINISHED`] when the run ended, with its result written as `main`
//! writes it, or [`PAUSED`] when it stopped where it was asked to. What the numbers mean is the program's own.
//!
//! The runner's environment names the pauses of every run of such a program (`WASM_RUSTC_PAUSES`: numbers, in the
//! order the program meets them, separated by commas). A program without the two entries runs whole, whatever the
//! environment names. Nothing is done between the parts: the same instance is called again, so a run in parts
//! that gives another result than the whole run shows a program that does not pause and go on cleanly. The
//! runner checks that for itself ([`crate::run`]): a run in parts is never answered from the run log, and faults
//! with `Impure` when the log holds another result for the same program and input.

use std::env;

use wasmtime::{Instance, Module};

use crate::engine::{Ended, State};
use crate::{Fault, wasi};

/// The entry that starts a run and stops at a pause.
pub const RUN_UNTIL: &str = "rp_analyse_run_until";

/// The entry that goes on with a paused run.
pub const RESUME_UNTIL: &str = "rp_analyse_resume_until";

/// What [`RESUME_UNTIL`] is given to go on to the run's end.
const TO_THE_END: i32 = 0;

/// The status of a call that ended the run.
const FINISHED: i32 = 0;

/// The status of a call that stopped at the pause it was given.
const PAUSED: i32 = 1;

/// The runner's own environment variable naming the pauses of a run in parts.
const PAUSES_VARIABLE: &str = "WASM_RUSTC_PAUSES";

/// How a program's run is driven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// From its start to its end in one call.
    Whole,
    /// In parts, stopping at each of these pauses in turn.
    InParts(Vec<i32>),
}

impl Entry {
    /// Whether the run is taken in parts.
    pub const fn is_in_parts(&self) -> bool {
        matches!(self, Self::InParts(_))
    }
}

/// Whether the runner's environment asks for runs in parts.
pub fn asked() -> bool {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    env::var_os(PAUSES_VARIABLE).is_some()
}

/// How a run of `module` is driven: in parts when the runner's environment names pauses and the module has the
/// two entries, and whole otherwise.
///
/// # Errors
///
/// A [`Fault`] of the runner's when the environment names something that is not a list of pause numbers.
pub fn entry_for(module: &Module) -> Result<Entry, Fault> {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    let Ok(named) = env::var(PAUSES_VARIABLE) else {
        return Ok(Entry::Whole);
    };
    let in_parts = module.get_export(RUN_UNTIL).is_some() && module.get_export(RESUME_UNTIL).is_some();
    if !in_parts {
        return Ok(Entry::Whole);
    }

    let pauses: Result<Vec<i32>, _> = named.split(',').map(|number| number.trim().parse::<i32>()).collect();
    match pauses {
        Ok(pauses) if !pauses.is_empty() && pauses.iter().all(|pause| *pause != TO_THE_END) => {
            Ok(Entry::InParts(pauses))
        }
        _ => Err(Fault::runner(format!("{PAUSES_VARIABLE}={named} is not a list of pause numbers"))),
    }
}

/// Runs the program of `instance` in parts, stopping at each of `pauses` in turn and then going on to the end: as
/// the engine runs `_start`. A pause the program does not stop at is one its run ended before, and the later ones
/// are never asked for. A status other than "finished" at the end is the exit `_start` would make with it.
pub fn call(store: &mut wasmtime::Store<State>, instance: &Instance, pauses: &[i32]) -> Result<(), Ended> {
    let run_until = instance.get_typed_func::<i32, i32>(&mut *store, RUN_UNTIL).map_err(Ended::NeverRan)?;
    let resume_until = instance.get_typed_func::<i32, i32>(&mut *store, RESUME_UNTIL).map_err(Ended::NeverRan)?;
    let (first, later) = pauses
        .split_first()
        .ok_or_else(|| Ended::NeverRan(wasmtime::Error::msg("a run in parts names at least one pause")))?;

    let mut status = run_until.call(&mut *store, *first).map_err(Ended::Stopped)?;
    for next in later.iter().copied().chain([TO_THE_END]) {
        if status != PAUSED {
            break;
        }
        status = resume_until.call(&mut *store, next).map_err(Ended::Stopped)?;
    }

    if status == FINISHED {
        return Ok(());
    }
    Err(Ended::Stopped(wasmtime::Error::new(wasi::Exit(status.cast_unsigned()))))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "test assertions")]

    use super::{FINISHED, PAUSED, RESUME_UNTIL, RUN_UNTIL, call};
    use crate::engine::{self, Ended, Limits, State};
    use crate::wasi::Exit;
    use crate::wasm_bytes::{module, name, quiet_world, section, unsigned};
    use wasmtime::{Instance, Module, Val};

    /// What marks a call of [`RESUME_UNTIL`] in the test module's record of its calls.
    const RESUMED: u8 = 0x80;

    /// A program of two entries that records each call in its memory, one byte a call from byte 0 on: the pause it
    /// was given, with [`RESUMED`] set for [`RESUME_UNTIL`]. Each call answers the value of the exported global
    /// `answer` when it is given a pause, and 0 when it is told to go on to the end.
    fn recording_module() -> Vec<u8> {
        let types = vec![1, 0x60, 1, 0x7f, 1, 0x7f];
        let functions = vec![2, 0, 0];
        let memories = [vec![1, 0x00], unsigned(1)].concat();
        // The count of calls so far, and the answer.
        let globals = vec![2, 0x7f, 0x01, 0x41, 0x00, 0x0b, 0x7f, 0x01, 0x41, 0x01, 0x0b];
        let exports = [
            vec![4],
            name("memory"),
            vec![2, 0],
            name("answer"),
            vec![3, 1],
            name(RUN_UNTIL),
            vec![0, 0],
            name(RESUME_UNTIL),
            vec![0, 1],
        ]
        .concat();

        let body = |recorded: &[u8]| {
            let code = [
                &[0x00, 0x23, 0x00][..],                     // no locals; global.get 0
                recorded,                                    // the byte to record
                &[0x3a, 0x00, 0x00],                         // i32.store8
                &[0x23, 0x00, 0x41, 0x01, 0x6a, 0x24, 0x00], // the count goes up by one
                &[0x20, 0x00, 0x41, 0x00, 0x47],             // local.get 0; i32.const 0; i32.ne
                &[0x23, 0x01, 0x6c, 0x0b],                   // global.get 1; i32.mul; end
            ]
            .concat();
            [unsigned(code.len() as u64), code].concat()
        };
        let run_until = body(&[0x20, 0x00]);
        let resume_until = body(&[0x20, 0x00, 0x41, 0x80, 0x01, 0x72]);
        let code = [vec![2], run_until, resume_until].concat();

        module(&[
            section(1, &types),
            section(3, &functions),
            section(5, &memories),
            section(6, &globals),
            section(7, &exports),
            section(10, &code),
        ])
    }

    /// Runs the recording program in parts with `answer` as its answer to a pause: how the run ended, and the
    /// calls it recorded.
    fn calls(pauses: &[i32], answer: i32) -> (Result<(), Ended>, Vec<u8>) {
        let engine = engine::engine(Limits { fuel: None, memory_limit_bytes: None }).unwrap();
        let module = Module::new(&engine, recording_module()).unwrap();
        let mut store = wasmtime::Store::new(&engine, State::new(quiet_world(), None));
        let instance = Instance::new(&mut store, &module, &[]).unwrap();
        instance.get_global(&mut store, "answer").unwrap().set(&mut store, Val::I32(answer)).unwrap();

        let ended = call(&mut store, &instance, pauses);
        let memory = instance.get_memory(&mut store, "memory").unwrap();
        let recorded = memory.data(&store).iter().copied().take_while(|byte| *byte != 0).collect();
        (ended, recorded)
    }

    #[test]
    fn a_run_in_parts_asks_for_each_pause_in_turn_and_no_further_than_the_run_goes() {
        // Catches: a paused run left where it paused (the program never told to go on to the end, so its result is
        // never written and the run looks like one that wrote none); a pause asked for out of turn or twice; a run
        // that ended early called again (the program has nothing paused, and faults); and a failing status taken
        // for the end of the run.
        let (ended, recorded) = calls(&[1, 2], PAUSED);
        assert!(ended.is_ok());
        assert_eq!(recorded, [1, 2 | RESUMED, RESUMED]);

        let (ended, recorded) = calls(&[1, 2], FINISHED);
        assert!(ended.is_ok());
        assert_eq!(recorded, [1]);

        let (ended, recorded) = calls(&[1, 2], 2);
        let Err(Ended::Stopped(error)) = ended else {
            panic!("a failing status is the run's exit")
        };
        assert!(matches!(error.downcast_ref::<Exit>(), Some(Exit(2))));
        assert_eq!(recorded, [1]);
    }
}
