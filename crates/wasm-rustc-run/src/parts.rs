//! A run taken in parts: the program returns to the runner part of the way through its work, with nothing on its
//! stack, and the runner calls it again to go on.
//!
//! A program that can be taken in parts exports two entries beside its `main`. [`RUN_UNTIL`] starts the run and
//! takes the number of the pause to stop at; [`RESUME_UNTIL`] goes on with it and takes the number of the next
//! pause, or [`TO_THE_END`]. Each answers [`FINISHED`] when the run ended, with its result written as `main`
//! writes it, [`PAUSED`] when it stopped where it was asked to, or [`NOT_AS_WHOLE`] when the run ended and the
//! program knows its result is not the one a whole run writes. What the numbers mean is the program's own.
//!
//! The runner's environment names the pauses of every run of such a program (`WASM_RUSTC_PAUSES`: numbers, in the
//! order the program meets them, separated by commas). A program without the two entries runs whole, whatever the
//! environment names. A run in parts that gives another result than the whole run shows a program that does not
//! pause and go on cleanly. The runner checks that for itself ([`crate::run`]): a run in parts is never answered
//! with a remembered result, and faults with `Impure` when another result is remembered for the same program and
//! input.
//!
//! A run that took anything its tasks worked out and whose compilation failed is thrown away and run again
//! whole ([`crate::run`]): what a failing compilation says is what a whole run says, whatever the tasks changed
//! about the order of its work. So is a run whose program answers [`NOT_AS_WHOLE`].
//!
//! Between two parts the same instance is called again, unless the environment also asks for an instance to each
//! part (`WASM_RUSTC_PAUSES_FRESH`, set to anything). Then the runner keeps the paused program whole, drops its
//! instance, and gives what it kept to a fresh one, which goes on ([`crate::snapshot::Paused`]): the same check
//! then shows whether everything a paused program is was kept.
//!
//! The environment may also name tasks for the paused program (`WASM_RUSTC_PAUSE_TASK`, [`crate::task`]). The
//! runner then keeps the program at a pause and gives what it kept to more instances, each of which does a task
//! and is dropped, before the run goes on.

use std::env;
use std::sync::Arc;
use std::time::Instant;

use wasmtime::{Engine, Instance, Module};

use crate::cores::{Core, Cores};
use crate::engine::{Ended, Limits, Said, State, TaskRun, Took};
use crate::snapshot::{Paused, TASK, place_beside_input};
use crate::task::Lowered;
use crate::wasi::Wasi;
use crate::{Fault, task, wasi};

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

/// The status of a call that ended the run with a result the program knows is not the one a whole run writes.
const NOT_AS_WHOLE: i32 = 3;

/// The runner's own environment variable naming the pauses of a run in parts.
const PAUSES_VARIABLE: &str = "WASM_RUSTC_PAUSES";

/// The runner's own environment variable asking, of a run in parts, for an instance to each part.
const FRESH_VARIABLE: &str = "WASM_RUSTC_PAUSES_FRESH";

/// How a program's run is driven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// From its start to its end in one call.
    Whole,
    /// In parts.
    InParts(Parts),
}

/// A run in parts: the pauses it stops at in turn, the instances its parts run in, and the task its paused program
/// is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parts {
    pub pauses: Vec<i32>,
    pub instances: Instances,
    pub tasks: Tasks,
    /// The cores of the build the run is part of. The run holds one; its tasks run on that one and on the idle
    /// ones.
    pub cores: Arc<Cores>,
}

/// How often a paused program's task is run, each time in an instance of its own given the same kept program: a
/// task whose answers differ is not a function of the program it was given.
pub const TASK_RUNS: usize = 2;

/// The task the program is given at each pause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tasks {
    /// None: the run only pauses and goes on.
    NoTask,
    /// This one, as the framed bytes of its artifact, [`TASK_RUNS`] times at each pause.
    Each(Arc<[u8]>),
    /// At this pause, the crate's units ([`crate::task::units`]): one task for each unit the paused program
    /// says it owes lowers it, and the run is handed the lowered units before it goes on.
    UnitsAt(i32),
    /// At this pause, the crate's bodies ([`crate::task::checked`]): tasks check them in groups and write what
    /// they worked out, and a task for each group reads that back against what it works out itself. The run is
    /// handed nothing.
    CheckedAt(i32),
    /// At this pause, the crate's bodies ([`crate::task::handed`]): tasks check them in groups, as many as the
    /// crate's size is worth, and the run is handed what each wrote before it goes on. When the run also pauses
    /// after its analysis, a second wave of tasks optimises the bodies there, and the run is handed that too
    /// ([`crate::task::Wave`]). When it pauses with code generation started as well, tasks lower its units, as
    /// [`Tasks::UnitsAt`] has them do.
    HandedAt(i32),
}

/// The instances the parts of a run are called in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instances {
    /// One: the instance that paused is called again.
    Same,
    /// One to each part: the paused program is kept, and goes on in a fresh instance given what was kept.
    Fresh,
}

impl Entry {
    /// Whether the run is taken in parts.
    pub const fn is_in_parts(&self) -> bool {
        matches!(self, Self::InParts(_))
    }

    /// Whether the run's program is kept at a pause, to go on in a fresh instance or to be given a task.
    pub const fn keeps(&self) -> bool {
        match self {
            Self::InParts(
                Parts { instances: Instances::Fresh, .. }
                | Parts { tasks: Tasks::Each(_) | Tasks::UnitsAt(_) | Tasks::CheckedAt(_) | Tasks::HandedAt(_), .. },
            ) => true,
            Self::Whole | Self::InParts(Parts { instances: Instances::Same, tasks: Tasks::NoTask, .. }) => false,
        }
    }
}

/// Whether the runner's environment asks for runs in parts.
pub fn asked() -> bool {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    env::var_os(PAUSES_VARIABLE).is_some()
}

/// Whether the runner's environment asks for runs in parts whose paused program is kept: to go on in a fresh
/// instance, or to be given `tasks`.
pub fn asked_to_keep(tasks: &Tasks) -> bool {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    let fresh = env::var_os(FRESH_VARIABLE).is_some();
    let tasked = *tasks != Tasks::NoTask;
    asked() && (fresh || tasked)
}

/// How a run of `module` is driven: in parts when the runner's environment names pauses and the module has the
/// two entries, and whole otherwise. A run in parts gives its paused program `tasks` when the module has the
/// entry for one, on its own core and the idle ones of `cores`.
///
/// # Errors
///
/// A [`Fault`] of the runner's when the environment names something that is not a list of pause numbers.
pub fn entry_for(module: &Module, tasks: Tasks, cores: &Arc<Cores>) -> Result<Entry, Fault> {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    let Ok(named) = env::var(PAUSES_VARIABLE) else {
        return Ok(Entry::Whole);
    };
    let in_parts = module.get_export(RUN_UNTIL).is_some() && module.get_export(RESUME_UNTIL).is_some();
    if !in_parts {
        return Ok(Entry::Whole);
    }

    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    let instances = match env::var_os(FRESH_VARIABLE) {
        Some(_) => Instances::Fresh,
        None => Instances::Same,
    };
    let tasks = match module.get_export(TASK) {
        Some(_) => tasks,
        None => Tasks::NoTask,
    };
    let pauses: Result<Vec<i32>, _> = named.split(',').map(|number| number.trim().parse::<i32>()).collect();
    match pauses {
        Ok(pauses) if !pauses.is_empty() && pauses.iter().all(|pause| *pause != TO_THE_END) => {
            Ok(Entry::InParts(Parts { pauses, instances, tasks, cores: Arc::clone(cores) }))
        }
        _ => Err(Fault::runner(format!("{PAUSES_VARIABLE}={named} is not a list of pause numbers"))),
    }
}

/// How a call of a program's entry ended, with the store and the instance it ran in: for a run in parts, the
/// last part's.
pub type Called = (Result<(), Ended>, wasmtime::Store<State>, Instance);

/// Runs the program of `instance` in parts, stopping at each pause of `parts` in turn and then going on to the
/// end: as the engine runs `_start`. A pause the program does not stop at is one its run ended before, and the
/// later ones are never asked for. A status other than "finished" at the end is the exit `_start` would make with
/// it.
///
/// # Errors
///
/// The runner's own [`Fault`] when a paused program could not be kept or given to a fresh instance; the run has
/// then no world left to look at.
pub fn call(
    engine: &Engine,
    module: &Module,
    limits: Limits,
    mut store: wasmtime::Store<State>,
    mut instance: Instance,
    parts: &Parts,
) -> Result<Called, Fault> {
    let Some((first, later)) = parts.pauses.split_first() else {
        return Err(Fault::runner("a run in parts names at least one pause"));
    };

    let mut at = *first;
    let mut called = entry(&mut store, &instance, RUN_UNTIL, at);
    for next in later.iter().copied().chain([TO_THE_END]) {
        let paused = matches!(called, Ok(PAUSED));
        if !paused {
            break;
        }
        (store, instance) = between(engine, module, limits, store, instance, parts, at)?;
        #[cfg(target_os = "linux")]
        if store.data().lends.any() {
            return Err(Fault::runner("a program was to go on while its memory was the image of another"));
        }
        called = entry(&mut store, &instance, RESUME_UNTIL, next);
        at = next;
    }

    let ended = match called {
        Ok(FINISHED) => Ok(()),
        Ok(NOT_AS_WHOLE) => {
            store.data_mut().said = Said::NotAsWhole;
            Ok(())
        }
        Ok(status) => Err(Ended::Stopped(wasmtime::Error::new(wasi::Exit(status.cast_unsigned())))),
        Err(ended) => Err(ended),
    };
    Ok((ended, store, instance))
}

/// What the tasks of a run do with its program, paused at one pause. Tasks that are run several at once come with
/// the cores they are run on beside the run's own.
enum Work {
    /// Nothing: the run only goes on.
    Nothing,
    /// This task, as the framed bytes of its artifact, [`TASK_RUNS`] times.
    Each(Arc<[u8]>),
    /// The units of these names are lowered, each by a task, for the run.
    Units(Vec<String>, Vec<Core>),
    /// The crate's bodies are checked in groups, and each group is read back.
    Checked,
    /// A wave of this many tasks checks or optimises the crate's bodies, for the run.
    Bodies(task::Wave, u64, Vec<Core>),
}

/// What the tasks of `parts` do with the program of `world`, paused at `at`. A run whose bodies are handed to it is
/// given its units too when it pauses with code generation started: each pause has the work that can be done
/// there. How much of it is done at once is as many cores as are idle then.
fn work_at(parts: &Parts, at: i32, world: &mut Wasi) -> Work {
    let cores = &parts.cores;
    match &parts.tasks {
        Tasks::Each(task) => Work::Each(Arc::clone(task)),
        Tasks::UnitsAt(pause) if *pause == at => units_owed(world, cores, Lowers::Always),
        Tasks::CheckedAt(pause) if *pause == at => Work::Checked,
        Tasks::HandedAt(pause) if *pause == at => wave_of(task::Wave::Checks, world, cores),
        Tasks::HandedAt(_) if at == task::AFTER_ANALYSIS => wave_of(task::Wave::Optimises, world, cores),
        Tasks::HandedAt(_) if at == task::CODE_STARTED => {
            // An environment that says how many groups every crate has is checking that tasks change no result,
            // and the units are part of that.
            let lowers = match task::groups_said() {
                Some(_) => Lowers::Always,
                None => Lowers::OnCoresEnough,
            };
            units_owed(world, cores, lowers)
        }
        Tasks::NoTask | Tasks::UnitsAt(_) | Tasks::CheckedAt(_) | Tasks::HandedAt(_) => Work::Nothing,
    }
}

/// When tasks lower the units a run owes.
#[derive(Clone, Copy)]
enum Lowers {
    /// Whenever it owes more than one.
    Always,
    /// When enough cores are idle for it to be sooner done than the run lowering them itself.
    OnCoresEnough,
}

/// The fewest cores worth lowering a crate's units on by tasks. A task that lowers a unit starts alone, and takes
/// about four times as long as the run takes over that unit among the others, so with fewer at once the run is
/// sooner done lowering them itself.
const FEWEST_CORES_TO_LOWER: usize = 6;

/// The lowering of the units the program of `world` says it owes, on the run's core and the idle ones of `cores`:
/// nothing when it owes too few to be worth tasks, or `lowers` says there are too few cores.
fn units_owed(world: &mut Wasi, cores: &Arc<Cores>, lowers: Lowers) -> Work {
    let owed = task::owed_units(world);
    if owed.len() < task::FEWEST_UNITS_FOR_TASKS {
        return Work::Nothing;
    }

    let beside = cores.take_idle(owed.len() - 1);
    let at_once = 1 + beside.len();
    let enough = match lowers {
        Lowers::Always => true,
        Lowers::OnCoresEnough => at_once >= FEWEST_CORES_TO_LOWER,
    };
    if !enough {
        return Work::Nothing;
    }
    Work::Units(owed, beside)
}

/// The fewest tasks a wave over a crate's bodies has: one task would do what the run does, in an instance it has
/// to start first.
const FEWEST_TASKS_A_WAVE: usize = 2;

/// The wave `wave` over the bodies of the crate the program of `world` says the size of, on the run's core and the
/// idle ones of `cores`. It has a task to each core, and no more than the crate's size is worth: nothing when the
/// crate is too small to be worth a group, or no core is idle. An environment that says how many groups every
/// crate has is given that many, however many cores are idle to run them.
fn wave_of(wave: task::Wave, world: &mut Wasi, cores: &Arc<Cores>) -> Work {
    if let Some(said) = task::groups_said() {
        if said == 0 {
            return Work::Nothing;
        }
        let most_beside = usize::try_from(said - 1).unwrap_or(usize::MAX);
        return Work::Bodies(wave, said, cores.take_idle(most_beside));
    }

    let worth = task::groups_worth(task::crate_definitions(world));
    if worth == 0 {
        return Work::Nothing;
    }
    let beside = cores.take_idle(worth - 1);
    let tasks = 1 + beside.len();
    if tasks < FEWEST_TASKS_A_WAVE {
        return Work::Nothing;
    }
    Work::Bodies(wave, tasks as u64, beside)
}

/// The name, under `/in`, of the lowered units a run is handed.
const HANDED_UNITS: &str = "units";

/// What the runner does with the program paused at `at` before the run goes on: the store and the instance the
/// run goes on in. The program is kept when it is given a task or goes on in a fresh instance. Each task is run
/// from what was kept, in an instance of its own, and what it left is added to the run's; then the run goes on in
/// the instance that paused, which no task touched, or in a fresh one given what was kept. What was kept, and
/// every instance given it, is gone when this returns, unless the run goes on in one: a program kept without a
/// copy of its memory is good only until the instance it was kept from is called ([`crate::memory_file`]).
fn between(
    engine: &Engine,
    module: &Module,
    limits: Limits,
    mut store: wasmtime::Store<State>,
    instance: Instance,
    parts: &Parts,
    at: i32,
) -> Result<(wasmtime::Store<State>, Instance), Fault> {
    let goes_on_fresh = parts.instances == Instances::Fresh;
    let work = work_at(parts, at, &mut store.data_mut().wasi);
    let has_task = !matches!(work, Work::Nothing);
    let keeps = goes_on_fresh || has_task;
    if !keeps {
        return Ok((store, instance));
    }

    let began = Instant::now();
    let kept = Paused::keep(engine, module, &mut store, &instance, limits)?;
    // What the run is handed before it goes on: each answer, and the name it is placed under beside the input.
    let mut handed: Vec<(String, Arc<[u8]>)> = Vec::new();
    let run_at = |((task, stop, wasi), dependencies): (task::Ran, Vec<task::Dependency>)| TaskRun {
        pause: at,
        task,
        stop,
        wasi,
        dependencies,
    };
    match work {
        Work::Nothing => {}
        Work::Each(task) => {
            for _ in 0..TASK_RUNS {
                let error = store.data().wasi.error_for_session();
                let (stop, wasi) = kept.task(engine, module, &task, &[], limits, error)?;
                store.data_mut().tasks.push(run_at(((Arc::clone(&task), stop, wasi), Vec::new())));
            }
        }
        Work::Units(owed, beside) => {
            let error = || store.data().wasi.error_for_session();
            let (ran, lowered) = task::units(engine, module, &kept, owed, limits, beside, error)?;
            store.data_mut().tasks.extend(ran.into_iter().map(|ran| run_at((ran, Vec::new()))));
            if let Lowered::Every(units) = lowered {
                handed.push((HANDED_UNITS.to_owned(), units));
            }
        }
        Work::Checked => {
            let error = || store.data().wasi.error_for_session();
            let ran = task::checked(engine, module, &kept, limits, &parts.cores, error)?;
            store.data_mut().tasks.extend(ran.into_iter().map(run_at));
        }
        Work::Bodies(wave, groups, beside) => {
            let error = || store.data().wasi.error_for_session();
            let (ran, written) = task::handed(engine, module, &kept, wave.tasks(groups)?, limits, beside, error)?;
            store.data_mut().tasks.extend(ran.into_iter().map(|ran| run_at((ran, Vec::new()))));
            let named = written.into_iter().enumerate();
            handed.extend(named.map(|(number, written)| (format!("{}{number}", wave.handed_as()), written)));
        }
    }
    if has_task {
        store.data_mut().tasks_millis += u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
    }

    let (mut store, instance) = match parts.instances {
        Instances::Same => (store, instance),
        Instances::Fresh => kept.replace(engine, module, store, limits)?,
    };
    for (name, answer) in &handed {
        place_beside_input(&mut store.data_mut().wasi, name, answer)?;
        store.data_mut().took = Took::FromTasks;
    }
    Ok((store, instance))
}

/// Calls the entry `name` of `instance` with `pause`: the status it answers.
fn entry(store: &mut wasmtime::Store<State>, instance: &Instance, name: &str, pause: i32) -> Result<i32, Ended> {
    let entry = instance.get_typed_func::<i32, i32>(&mut *store, name).map_err(Ended::NeverRan)?;
    entry.call(&mut *store, pause).map_err(Ended::Stopped)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "test assertions")]

    use super::{
        FINISHED, Instances, NOT_AS_WHOLE, PAUSED, Parts, RESUME_UNTIL, RUN_UNTIL, TASK_RUNS, Tasks, Work, call,
        work_at,
    };
    use crate::Fault;
    use crate::cores::{Cores, Priority};
    use crate::engine::{self, Ended, Limits, Said, State, Stop};
    use crate::snapshot::TASK;
    use crate::task::{AFTER_ANALYSIS, CODE_STARTED, Wave};
    use crate::wasi::{Exit, Files, Wasi};
    use crate::wasm_bytes::{module, name, section, unsigned};
    use std::io;
    use std::sync::Arc;
    use wasm_rustc_contracts::{CrateSize, Kind, Units, frame};
    use wasmtime::{Instance, Module, Val};

    /// What marks a call of [`RESUME_UNTIL`] in the test module's record of its calls.
    const RESUMED: u8 = 0x80;

    /// What the test module's task entry records.
    const TASKED: u8 = 0x40;

    /// A world with nothing in it but `/in`, where a task is placed.
    fn world() -> Wasi {
        let mut files = Files::new();
        files.place_directory(Files::ROOT, "in", false);
        Wasi::new(files, Box::new(io::empty()), Box::new(io::sink()), Box::new(io::sink()))
    }

    /// A world as a paused program leaves it: `/out/size` says the crate has `definitions` definitions, and
    /// `/out/units` names the units `owed`.
    fn paused_world(definitions: u64, owed: &[&str]) -> Wasi {
        fn leave<K: Kind>(files: &mut Files, out: usize, name: &str, artifact: &K) {
            let file = files.create_file(out, name).unwrap();
            *files.written(file).unwrap() = frame(artifact).unwrap();
        }
        let mut world = world();
        let files = world.files_mut();
        let out = files.place_directory(Files::ROOT, "out", true);
        leave(files, out, "size", &CrateSize { definitions });
        leave(files, out, "units", &Units { names: owed.iter().map(|name| (*name).to_owned()).collect() });
        world
    }

    #[test]
    fn a_run_handed_its_bodies_has_at_each_pause_the_work_that_can_be_done_there_as_wide_as_the_idle_cores() {
        // Catches a wave given at another pause than its own (bodies optimised before the run holds their MIR,
        // which costs what the second wave saves; units lowered where none is owed); a wave wider than the cores
        // nobody is using, whose tasks repeat each other's work on cores other crates were waiting for; a wave of
        // one task, which does what the run does after starting an instance to do it; units lowered by tasks on
        // too few cores to be sooner done than the run; and a crate of few definitions given tasks at all.
        const ITEMS_CHECKED: i32 = 4;
        let large = 350 * 8;
        let units = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let work = |cores: usize, pause: i32, definitions: u64, owed: &[&str]| {
            let cores = Cores::new(cores);
            let _the_runs_own = cores.take(Priority::default());
            let pauses = vec![ITEMS_CHECKED, AFTER_ANALYSIS, CODE_STARTED];
            let parts = Parts { pauses, instances: Instances::Same, tasks: Tasks::HandedAt(ITEMS_CHECKED), cores };
            work_at(&parts, pause, &mut paused_world(definitions, owed))
        };

        let wide = work(16, ITEMS_CHECKED, large, &units);
        assert!(matches!(wide, Work::Bodies(Wave::Checks, 8, beside) if beside.len() == 7));
        let narrow = work(4, ITEMS_CHECKED, large, &units);
        assert!(matches!(narrow, Work::Bodies(Wave::Checks, 4, beside) if beside.len() == 3));
        assert!(matches!(work(1, ITEMS_CHECKED, large, &units), Work::Nothing));
        assert!(matches!(work(16, ITEMS_CHECKED, 350, &units), Work::Nothing));
        assert!(matches!(work(16, 1, large, &units), Work::Nothing));

        let second = work(16, AFTER_ANALYSIS, large, &units);
        assert!(matches!(second, Work::Bodies(Wave::Optimises, 8, beside) if beside.len() == 7));

        let Work::Units(owed, beside) = work(16, CODE_STARTED, large, &units) else {
            panic!("a run handed its bodies has its units lowered by tasks")
        };
        assert_eq!(owed, units);
        assert_eq!(beside.len(), 7);
        assert!(matches!(work(4, CODE_STARTED, large, &units), Work::Nothing));
        assert!(matches!(work(16, CODE_STARTED, large, &units[..2]), Work::Nothing));
        assert!(matches!(work(16, CODE_STARTED, large, &units[..1]), Work::Nothing));
    }

    /// A program of two entries that records each call in its memory, one byte a call from byte 0 on: the pause it
    /// was given, with [`RESUMED`] set for [`RESUME_UNTIL`]. Each call answers the value of the exported global
    /// `answer` when it is given a pause, and 0 when it is told to go on to the end. Where the next call is
    /// recorded is the exported global `count`, so everything the program is lies in its memory and its two
    /// globals.
    ///
    /// Its task entry records a call of its own ([`TASKED`]) and answers 0 when the first byte of the record is
    /// the pause the run began with, 1, which it is only in a program that has been called once.
    fn recording_module() -> Vec<u8> {
        let types = vec![2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7f];
        let functions = vec![3, 0, 0, 1];
        let memories = [vec![1, 0x00], unsigned(1)].concat();
        // The count of calls so far, and the answer.
        let globals = vec![2, 0x7f, 0x01, 0x41, 0x00, 0x0b, 0x7f, 0x01, 0x41, 0x01, 0x0b];
        let exports = [
            vec![6],
            name("memory"),
            vec![2, 0],
            name("count"),
            vec![3, 0],
            name("answer"),
            vec![3, 1],
            name(RUN_UNTIL),
            vec![0, 0],
            name(RESUME_UNTIL),
            vec![0, 1],
            name(TASK),
            vec![0, 2],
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
        let task = [
            &[0x00, 0x23, 0x00, 0x41, 0xc0, 0x00, 0x3a, 0x00, 0x00][..], // no locals; the record takes `TASKED`
            &[0x23, 0x00, 0x41, 0x01, 0x6a, 0x24, 0x00],                 // the count goes up by one
            &[0x41, 0x00, 0x2d, 0x00, 0x00, 0x41, 0x01, 0x47, 0x0b],     // the first byte recorded is not 1; end
        ]
        .concat();
        let task = [unsigned(task.len() as u64), task].concat();
        let code = [vec![3], run_until, resume_until, task].concat();
        // One page of the memory starts as data, past the record: the engine keeps a module's data as an image of
        // its own, which it must not lay over a memory made for kept programs.
        let data = [vec![1, 0x00, 0x41, 0x80, 0x20, 0x0b], unsigned(4), vec![0xda; 4]].concat();

        module(&[
            section(1, &types),
            section(3, &functions),
            section(5, &memories),
            section(6, &globals),
            section(7, &exports),
            section(10, &code),
            section(11, &data),
        ])
    }

    /// How a test's engine is built: [`engine::engine`] or [`engine::engine_for_kept`].
    type Built = fn(Limits) -> Result<wasmtime::Engine, Fault>;

    /// The two engines a run in parts has: every way of keeping a program is tried under both.
    const ENGINES: [Built; 2] = [engine::engine, engine::engine_for_kept];

    /// Runs the recording program in parts, in an engine `built` builds, with `answer` as its answer to a pause:
    /// how the run ended, the calls the run's own program recorded, and the run's state at its end.
    fn calls(
        built: Built,
        pauses: &[i32],
        instances: Instances,
        tasks: Tasks,
        answer: i32,
    ) -> (Result<(), Ended>, Vec<u8>, State) {
        let limits = Limits { fuel: None, memory_limit_bytes: None };
        let engine = built(limits).unwrap();
        let module = Module::new(&engine, recording_module()).unwrap();
        let mut store = wasmtime::Store::new(&engine, State::new(world(), None));
        let instance = Instance::new(&mut store, &module, &[]).unwrap();
        instance.get_global(&mut store, "answer").unwrap().set(&mut store, Val::I32(answer)).unwrap();

        let parts = Parts { pauses: pauses.to_vec(), instances, tasks, cores: Cores::new(1) };
        let (ended, mut store, instance) = call(&engine, &module, limits, store, instance, &parts).unwrap();
        let memory = instance.get_memory(&mut store, "memory").unwrap();
        let recorded = memory.data(&store).iter().copied().take_while(|byte| *byte != 0).collect();
        (ended, recorded, store.into_data())
    }

    #[test]
    fn a_program_that_says_its_result_is_not_a_whole_runs_ends_the_run_with_that_said() {
        // Catches the status taken for a failing exit (the run faults, where the crate was to be run whole) and
        // taken for the plain end (what the program left is accepted as the result).
        let (ended, recorded, state) = calls(engine::engine, &[4, 2], Instances::Same, Tasks::NoTask, NOT_AS_WHOLE);
        assert!(ended.is_ok());
        assert_eq!(recorded, [4]);
        assert_eq!(state.said, Said::NotAsWhole);

        let (_, _, state) = calls(engine::engine, &[4, 2], Instances::Same, Tasks::NoTask, FINISHED);
        assert_eq!(state.said, Said::Nothing);
    }

    #[test]
    fn a_run_in_parts_asks_for_each_pause_in_turn_and_no_further_than_the_run_goes() {
        // Catches: a paused run left where it paused (the program never told to go on to the end, so its result is
        // never written and the run looks like one that wrote none); a pause asked for out of turn or twice; a run
        // that ended early called again (the program has nothing paused, and faults); and a failing status taken
        // for the end of the run.
        let (ended, recorded, _) = calls(engine::engine, &[1, 2], Instances::Same, Tasks::NoTask, PAUSED);
        assert!(ended.is_ok());
        assert_eq!(recorded, [1, 2 | RESUMED, RESUMED]);

        let (ended, recorded, _) = calls(engine::engine, &[1, 2], Instances::Same, Tasks::NoTask, FINISHED);
        assert!(ended.is_ok());
        assert_eq!(recorded, [1]);

        let (ended, recorded, _) = calls(engine::engine, &[1, 2], Instances::Same, Tasks::NoTask, 2);
        let Err(Ended::Stopped(error)) = ended else {
            panic!("a failing status is the run's exit")
        };
        assert!(matches!(error.downcast_ref::<Exit>(), Some(Exit(2))));
        assert_eq!(recorded, [1]);
    }

    #[test]
    fn a_run_whose_parts_each_have_an_instance_goes_on_where_the_one_before_stopped() {
        // Catches a paused program given to its next instance without its memory (the calls recorded so far are
        // gone, and the record starts at the part that went on) or without its globals (the count starts over and
        // each later call is recorded over the first). Under the engine for kept programs the first part's memory
        // is its file and the second's is mapped from it, so the third is kept from a memory that is no longer
        // its file: taken for one, it would be given as the stale file.
        for built in ENGINES {
            let (ended, recorded, _) = calls(built, &[1, 2], Instances::Fresh, Tasks::NoTask, PAUSED);
            assert!(ended.is_ok());
            assert_eq!(recorded, [1, 2 | RESUMED, RESUMED]);
        }
    }

    #[test]
    fn a_task_is_done_on_what_was_kept_and_leaves_the_run_as_it_was() {
        // Catches a task done in the instance the run goes on in (its call shows in the run's record, or the run
        // goes on from where the task left the program), a task given a fresh program in place of the kept one (it
        // does not find the call recorded before the pause, and answers a failing status), a task whose world lacks
        // its `/in/task`, and a pause whose task is done once or not at all. Under the engine for kept programs
        // a task's instance is mapped from the run's own memory file: a task that wrote through to it would show
        // in the run's record too.
        let ways = ENGINES.into_iter().flat_map(|built| [(built, Instances::Same), (built, Instances::Fresh)]);
        for (built, instances) in ways {
            let task: Arc<[u8]> = Arc::from(&b"the framed bytes of a task"[..]);
            let (ended, recorded, state) = calls(built, &[1, 2], instances, Tasks::Each(task), PAUSED);
            let tasks = state.tasks;
            assert!(ended.is_ok());
            assert_eq!(recorded, [1, 2 | RESUMED, RESUMED], "{instances:?}");
            assert!(!recorded.contains(&TASKED));

            let at: Vec<i32> = tasks.iter().map(|task| task.pause).collect();
            let expected: Vec<i32> = [1, 2].into_iter().flat_map(|pause| [pause; TASK_RUNS]).collect();
            assert_eq!(at, expected, "{instances:?}");
            for task in tasks {
                assert!(matches!(task.stop, Stop::Exited), "{instances:?}: a task at pause {}", task.pause);
                assert!(task.wasi.into_files().find(Files::ROOT, "in/task").is_ok());
            }
        }
    }
}
