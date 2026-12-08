//! A run that returns to the runner part of the way through its compilation, and goes on in a later call.
//!
//! The run's world is as a whole run leaves it at that point: the scratch directory exists, the compiler's two
//! standard streams are files beside it, and the working directory is the compiler's output directory. Nothing is
//! under `/out` but the scratch directory until the run finishes, which it does exactly as a whole run does.

use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use wasm_rustc_contracts::{CheckedBodies, CrateSize, LoweredUnits, Units};
use wasm_rustc_program::{ProgramError, Run};

use super::input::Prepared;
use super::{Fault, Held, Texts, begin, finish, refusal};
use crate::backend;
use crate::compile::Outcome;
use crate::handed;
use crate::pause::{self, Pause, Reached};

/// Starts the program as the target links it, the standard library's runtime around the program's `main`, and
/// answers the status `main` returns. For the entry a runner calls in place of the program's start: the run then
/// begins as a whole run begins, and a panic names the thread `main`, as a whole run's does.
///
/// The symbol is declared here and not beside `main`, where the compiler refuses a second declaration of the
/// entry it generates.
pub fn start() -> i32 {
    unsafe extern "C" {
        fn __main_void() -> i32;
    }
    // SAFETY: the entry of this program, which takes nothing. The runner calls the entry that reaches this in
    // place of the program's start, so nothing has called it before.
    unsafe { __main_void() }
}

/// How far a run got in one call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// To its end: the result is written.
    Finished,
    /// To the pause it was asked for: nothing is written, and the run goes on with [`resume`].
    Paused,
}

/// What a paused run holds beside the compilation itself.
struct PausedRun {
    compilation: pause::Paused,
    held: Held,
    scratch: PathBuf,
}

/// The name, under `/out` and under `/in`, of what a paused run and its runner say about the units the run owes:
/// the run leaves their names at `/out/units`, and the runner hands them lowered at `/in/units`.
const OWED_UNITS: &str = "units";

/// The run this program has paused, when it has.
enum Kept {
    Nothing,
    Run(PausedRun),
}

/// The name, under `/out`, of what a paused run says about how large its crate is.
const CRATE_SIZE: &str = "size";

/// What the name, under `/in`, of each group of bodies tasks checked begins with: its number follows.
const HANDED_CHECKED: &str = "checked-";

static KEPT: Mutex<Kept> = Mutex::new(Kept::Nothing);

/// Runs one compilation under the run contract up to `pause`, or to its end when it ends before it gets there.
///
/// # Errors
///
/// Those of [`super::run`].
pub fn run_until(run: &Run, scratch: &Path, pause: Pause) -> Result<Progress, Fault> {
    let request = match begin(run, scratch)? {
        Prepared::Request(request) => request,
        Prepared::Refused(refused) => {
            finish(run, scratch, refusal::outcome(&refused), Texts::default())?;
            return Ok(Progress::Finished);
        }
    };

    let held = Held::take(scratch).map_err(Fault::Streams)?;
    let reached = pause::compile_until(request, backend::lowering(), pause);
    settle(run, scratch.to_path_buf(), held, reached)
}

/// Where a paused run goes on to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Onward {
    ToTheEnd,
    Until(Pause),
}

/// Goes on with the run this program paused, to its end or up to a later pause.
///
/// # Errors
///
/// Those of [`super::run`], and [`Fault::NotCarried`] when no run is paused.
pub fn resume(run: &Run, onward: Onward) -> Result<Progress, Fault> {
    let kept = mem::replace(&mut *KEPT.lock().unwrap(), Kept::Nothing);
    let Kept::Run(PausedRun { compilation, held, scratch }) = kept else {
        return Err(Fault::NotCarried("going on with a run that is not paused".to_owned()));
    };

    // A compilation that owes its units takes them from the runner when it was given them (`/in/units`: tasks
    // lowered them), and lowers them itself when it was not.
    run.take_away(OWED_UNITS)?;
    run.take_away(CRATE_SIZE)?;
    if compilation.owes_units()
        && let Some(lowered) = run.given::<LoweredUnits>(OWED_UNITS)?
    {
        compilation.take_units_by_tasks(lowered.units);
    }

    // What tasks worked out about the crate's bodies, when the runner had tasks check them: the compilation
    // answers its queries from it where it can, and checks the rest itself.
    let checked = given_checked(run)?;
    if !checked.is_empty() {
        handed::hand(checked);
    }

    let reached = match onward {
        Onward::ToTheEnd => compilation.resume().map(Reached::End),
        Onward::Until(pause) => compilation.resume_until(pause),
    };
    settle(run, scratch, held, reached)
}

/// What the runner handed the run of the crate's bodies as tasks checked them: what each task wrote, at
/// `/in/checked-0`, `/in/checked-1` and so on, as far as the names go.
fn given_checked(run: &Run) -> Result<Vec<Vec<u8>>, Fault> {
    let mut checked = Vec::new();
    while let Some(CheckedBodies(written)) = run.given(&format!("{HANDED_CHECKED}{}", checked.len()))? {
        checked.push(written);
    }
    Ok(checked)
}

/// Looks at the compilation this program has paused: none when it has paused none.
pub(super) fn paused<T>(look: impl FnOnce(&pause::Paused) -> T) -> Option<T> {
    match &*KEPT.lock().unwrap() {
        Kept::Run(run) => Some(look(&run.compilation)),
        Kept::Nothing => None,
    }
}

/// Keeps a run whose compilation paused, and finishes one whose compilation ended, as a whole run finishes: the
/// streams are given back before the compilation's own failure is looked at.
fn settle(
    run: &Run,
    scratch: PathBuf,
    held: Held,
    reached: Result<Reached, ProgramError>,
) -> Result<Progress, Fault> {
    let ended: Result<Outcome, ProgramError> = match reached {
        Ok(Reached::Paused(compilation)) => {
            // A compilation that owes its units says which, for a runner that has tasks lower them.
            let owed = compilation.owed_units();
            if !owed.is_empty() {
                run.leave(OWED_UNITS, &Units { names: owed })?;
            }
            // And how large its crate is, for a runner that decides how many tasks it is worth.
            run.leave(CRATE_SIZE, &CrateSize { definitions: compilation.definitions() })?;
            *KEPT.lock().unwrap() = Kept::Run(PausedRun { compilation, held, scratch });
            return Ok(Progress::Paused);
        }
        Ok(Reached::End(outcome)) => Ok(outcome),
        Err(error) => Err(error),
    };

    let texts = held.give_back().map_err(Fault::Streams)?;
    finish(run, &scratch, ended?, texts)?;
    Ok(Progress::Finished)
}
