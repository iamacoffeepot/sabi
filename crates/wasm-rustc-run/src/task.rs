//! Tasks: pieces of work a program does on what it has paused, each in an instance of its own, and the record the
//! runner keeps of each answer.
//!
//! A task's answer is remembered under a key, as a run's result is remembered under its program and input. The
//! key is a digest of the program, the pause, the task, and the task's dependencies: a list of names, each with
//! the digest of what the answer depended on under that name. Nothing reads the key apart: it is found or it is
//! not. Today a task has one dependency, the whole input of the run it was forked from, so any change to the crate
//! gives every task of it a new key. A task that depends on less (the crate's interface and one body, say) names
//! those in the same list, and the key and the record are as they are now.
//!
//! The record is a line of the run log (`"event":"task"`): the key, the answer's digest, and the dependencies.
//!
//! Tasks are run today only where the runner's environment asks (`WASM_RUSTC_PAUSE_TASK`, with
//! `WASM_RUSTC_PAUSES`). `bodies` gives every paused program of a run in parts that task, twice. `units` gives the
//! program paused after analysis the task that splits the crate into units, keeps the program that answered, and
//! gives that one a task for each unit, which lowers it ([`units`]).
//!
//! The answers of one task at one pause must be the same artifact, and the same as the one remembered under the
//! key; and the units lowered by tasks must be the units of the run's own result. A difference is the fault
//! `Impure`. A task that faults has no answer, which is recorded (`"event":"task-fault"`) and does not fail the
//! run it was forked from.

use crate::engine::{Limits, PROGRAM_STACK_BYTES, Stop, TaskRun};
use crate::log::RunLog;
use crate::parts::Tasks;
use crate::snapshot::{Paused, Stepped};
use crate::view::View;
use crate::wasi::{Files, Wasi};
use crate::{Fault, FaultReason, Request, check};
use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use wasm_rustc_contracts::{
    AnalyseOutcome, AnalyseResult, Bodies, BodiesTask, Kind, LowerUnitTask, Ref, Tag, UnitIr, Units, UnitsTask, frame,
    tag_of, unframe,
};
use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;
use wasmtime::{Engine, Module};

/// The number the analyse program gives its pause after analysis, where a crate can be split into units.
const AFTER_ANALYSIS: i32 = 2;

/// The runner's own environment variable naming the task every paused program of a run in parts is given.
const TASK_VARIABLE: &str = "WASM_RUSTC_PAUSE_TASK";

/// One thing a task's answer depended on: a name the task's kind gives it, and the digest of what was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    /// A word without spaces, such as `input`.
    pub name: &'static str,
    pub digest: Digest,
}

/// The key the answer of `task` is remembered under, for `program` paused at `pause`, given what the answer
/// depends on. The order `dependencies` are given in does not matter.
#[must_use]
pub fn key(program: Digest, pause: i32, task: Digest, dependencies: &[Dependency]) -> Digest {
    let mut sorted: Vec<&Dependency> = dependencies.iter().collect();
    sorted.sort_by_key(|dependency| (dependency.name, dependency.digest));

    let mut text = format!("wasm-rustc task key 1\nprogram {program}\npause {pause}\ntask {task}\n");
    for dependency in sorted {
        let _ = writeln!(text, "dependency {} {}", dependency.name, dependency.digest);
    }
    Digest::of(text.as_bytes())
}

/// What the answer of any task depends on today: the whole input of the run it was forked from.
fn dependencies_of(request: &Request) -> Vec<Dependency> {
    vec![Dependency { name: "input", digest: request.input }]
}

/// The tasks the runner's environment asks the paused program of a run in parts be given: none when it names
/// none.
///
/// # Errors
///
/// A [`Fault`] of the runner's when the environment names no task these contracts have.
pub fn asked() -> Result<Tasks, Fault> {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    let Ok(named) = env::var(TASK_VARIABLE) else {
        return Ok(Tasks::NoTask);
    };
    match named.as_str() {
        "bodies" => Ok(Tasks::Each(framed(&BodiesTask)?)),
        "units" => Ok(Tasks::UnitsAt(AFTER_ANALYSIS)),
        _ => Err(Fault::runner(format!("{TASK_VARIABLE}={named} names no task"))),
    }
}

/// The framed bytes of a task's artifact.
fn framed<K: Kind>(task: &K) -> Result<Arc<[u8]>, Fault> {
    frame(task).map(Arc::from).map_err(Fault::runner)
}

/// The kind the answer of `task` must be: none for a task these contracts do not have.
fn answer_kind(task: &[u8]) -> Option<Tag> {
    let kind = tag_of(task).ok()?;
    let answers = [(BodiesTask::TAG, Bodies::TAG), (UnitsTask::TAG, Units::TAG), (LowerUnitTask::TAG, UnitIr::TAG)];
    answers.into_iter().find(|(task, _)| *task == kind).map(|(_, answer)| answer)
}

/// A task as it ended: its artifact's framed bytes, how its instance stopped, and its world.
pub type Ran = (Arc<[u8]>, Stop, Wasi);

/// Lowers the units of the crate `kept` has paused after analysis, each as a task of its own. One task splits the
/// crate into units and names them; the program that answered it holds the split, so it is kept in its turn and
/// given one task for each unit named, which lowers that unit. Each task's instance gets a standard error from
/// `error`. Every task as it ended, the splitting task first.
///
/// # Errors
///
/// The runner's own [`Fault`] when a program could not be kept or given to an instance.
pub fn units(
    engine: &Engine,
    module: &Module,
    kept: &Paused,
    limits: Limits,
    error: impl Fn() -> Box<dyn Write + Send>,
) -> Result<Vec<Ran>, Fault> {
    let split = framed(&UnitsTask)?;
    let (mut world, split_program) = match kept.step(engine, module, &split, limits, error())? {
        Stepped::Answered(world, program) => (world, program),
        Stepped::Stopped(stop, world) => return Ok(vec![(split, stop, world)]),
    };

    // An answer that is no `Units` names nothing here, and is refused when the run's tasks are settled.
    let names = written(&mut world, "out/result")
        .and_then(|answer| unframe::<Units>(&answer).ok())
        .map_or_else(Vec::new, |units| units.names);

    let mut jobs = Vec::new();
    for name in names {
        jobs.push((framed(&LowerUnitTask { name })?, error()));
    }
    let mut ran = vec![(split, Stop::Exited, world)];
    ran.extend(each_on_threads(engine, module, &split_program, limits, jobs)?);
    Ok(ran)
}

/// The runner's own environment variable giving the most threads tasks are run on at once.
const THREADS_VARIABLE: &str = "WASM_RUSTC_TASK_THREADS";

/// The most threads tasks are run on at once when the environment does not say.
const DEFAULT_THREADS: usize = 8;

/// How many threads `tasks` tasks are run on: as many as the environment allows and the host has, and no more
/// than there are tasks.
fn threads_for(tasks: usize) -> usize {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    let allowed = env::var(THREADS_VARIABLE).ok().and_then(|allowed| allowed.parse::<usize>().ok());
    let host = thread::available_parallelism().map_or(1, usize::from);
    allowed.unwrap_or(DEFAULT_THREADS).min(host).min(tasks).max(1)
}

/// A task to run: its artifact's framed bytes, and its instance's standard error.
type Job = (Arc<[u8]>, Box<dyn Write + Send>);

/// Runs each of `jobs` on the program `kept`, each in an instance of its own, several at once: every task as it
/// ended, in the order of `jobs`. An instance shares nothing with another that either can change, so the order
/// the tasks end in changes no answer.
///
/// # Errors
///
/// The runner's own [`Fault`] when a thread cannot be started, a task's thread panics, or the kept program
/// cannot be given to an instance.
fn each_on_threads(
    engine: &Engine,
    module: &Module,
    kept: &Paused,
    limits: Limits,
    jobs: Vec<Job>,
) -> Result<Vec<Ran>, Fault> {
    let tasks = jobs.len();
    let threads = threads_for(tasks);
    let waiting: Mutex<Vec<(usize, Job)>> = Mutex::new(jobs.into_iter().enumerate().rev().collect());
    let done: Mutex<Vec<(usize, Result<Ran, Fault>)>> = Mutex::new(Vec::new());

    let work = || {
        loop {
            let next = waiting.lock().map_or(None, |mut waiting| waiting.pop());
            let Some((index, (task, error))) = next else {
                return;
            };
            let ran = kept.task(engine, module, &task, limits, error).map(|(stop, world)| (task, stop, world));
            if let Ok(mut done) = done.lock() {
                done.push((index, ran));
            }
        }
    };
    let started: Result<(), Fault> = thread::scope(|scope| {
        for _ in 0..threads {
            let builder = thread::Builder::new().name("task".to_string()).stack_size(PROGRAM_STACK_BYTES);
            builder
                .spawn_scoped(scope, work)
                .map_err(|error| Fault::runner(format!("starting a task's thread: {error}")))?;
        }
        Ok(())
    });
    started?;

    let mut done = done.into_inner().map_err(|_| Fault::runner("the runner panicked while a task ran"))?;
    if done.len() != tasks {
        return Err(Fault::runner("the runner panicked while a task ran"));
    }
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, ran)| ran).collect()
}

/// The bytes of the file a program wrote at `path` in `world`: none when there is no such file.
fn written(world: &mut Wasi, path: &str) -> Option<Vec<u8>> {
    let files = world.files_mut();
    let node = files.find(Files::ROOT, path).ok()?;
    files.written(node).ok().map(|bytes| bytes.clone())
}

/// Checks and records what the tasks of one run left, whose own result is `result` and which waited
/// `tasks_millis` for them. The answers of one task at
/// one pause must be one artifact, and the one remembered under the task's key if one is; and when tasks lowered
/// the crate's units, those must be the units of `result`.
///
/// # Errors
///
/// The fault `Impure` when two runs of a task from one kept program differ, an answer differs from the one
/// remembered, or the units lowered by tasks are not the run's; the runner's own [`Fault`] when the log or the
/// result cannot be read or written.
pub fn settle(
    store: &Store,
    request: &Request,
    view: &View,
    closure: &BTreeSet<Digest>,
    result: Digest,
    runs: Vec<TaskRun>,
    tasks_millis: u64,
) -> Result<(), Fault> {
    if runs.is_empty() {
        return Ok(());
    }
    let log = RunLog::of(store);
    let dependencies = dependencies_of(request);

    let mut answered: Vec<Answered> = Vec::new();
    for TaskRun { pause, task, stop, wasi } in runs {
        let answer = match (stop, answer_kind(&task)) {
            (Stop::Exited, Some(kind)) => check::accept(store, view.left(wasi.into_files()), closure, kind),
            (Stop::Exited, None) => Err(Fault::runner("a task of a kind the runner does not know the answer of")),
            (Stop::Fault(fault), _) => Err(fault),
        };
        let lowers = tag_of(&task).is_ok_and(|kind| kind == LowerUnitTask::TAG);
        answered.push(Answered { pause, task: Digest::of(&task), lowers, answer });
    }

    for same_task in answered.chunk_by(|first, second| (first.pause, first.task) == (second.pause, second.task)) {
        let Answered { pause, task, answer: first, .. } = &same_task[0];
        let key = key(request.program, *pause, *task, &dependencies);
        if let Some(other) = same_task.iter().find(|other| !same_answer(first, &other.answer)) {
            let detail = format!("the task at pause {pause} gave {} and then {}", said(first), said(&other.answer));
            return Err(Fault::new(FaultReason::Impure, detail));
        }

        match first {
            Ok(answer) => {
                let remembered = log.remembered_task(key).map_err(Fault::runner)?;
                if let Some(remembered) = remembered.filter(|remembered| remembered != answer) {
                    let detail =
                        format!("the task at pause {pause} gave {answer} and the answer remembered is {remembered}");
                    return Err(Fault::new(FaultReason::Impure, detail));
                }
                log.task(request, *pause, *task, key, *answer, &dependencies).map_err(Fault::runner)?;
            }
            Err(fault) => log.task_fault(request, *pause, *task, key, fault).map_err(Fault::runner)?,
        }
    }

    let lowered: Vec<&Answered> = answered.iter().filter(|answered| answered.lowers).collect();
    let compared = same_units_as_the_run(store, result, &lowered)?;
    if let Compared::Same(units) = compared {
        log.units_by_tasks(request, units, tasks_millis).map_err(Fault::runner)?;
    }
    Ok(())
}

/// One task of a run as it was answered.
struct Answered {
    pause: i32,
    /// The digest of the task's artifact.
    task: Digest,
    /// Whether the task lowers a unit.
    lowers: bool,
    answer: Result<Digest, Fault>,
}

/// What came of comparing the units lowered by tasks with the run's own.
enum Compared {
    /// Nothing to compare: no task lowered a unit, or the run gave none.
    Nothing,
    /// The tasks' units are the run's: this many.
    Same(usize),
}

/// Compares the units `lowered` by tasks with the units of the run's own result: they must be the same artifacts,
/// no more and no fewer. A run that gave no units is not compared: the compiler did not lower the crate (an error,
/// an option that stops before code), whatever a task forked before that point made of it. A run whose tasks
/// lowered nothing is not compared either: its tasks were of another kind, or found a crate that is not lowered.
fn same_units_as_the_run(store: &Store, result: Digest, lowered: &[&Answered]) -> Result<Compared, Fault> {
    if lowered.is_empty() {
        return Ok(Compared::Nothing);
    }
    let result: AnalyseResult = unframe(&store.get(result).map_err(Fault::runner)?).map_err(Fault::runner)?;
    let AnalyseOutcome::Compiled { units, .. } = result.outcome else {
        return Ok(Compared::Nothing);
    };
    if units.is_empty() {
        return Ok(Compared::Nothing);
    }

    let of_the_run: BTreeSet<Digest> = units.iter().map(Ref::digest).collect();
    let by_tasks: BTreeSet<Digest> = lowered.iter().filter_map(|task| task.answer.as_ref().ok()).copied().collect();
    let every_task_answered = lowered.iter().all(|task| task.answer.is_ok());
    let same = every_task_answered && of_the_run == by_tasks;
    if same {
        return Ok(Compared::Same(of_the_run.len()));
    }
    let detail = format!(
        "the run gave {} units and its tasks lowered {} of {}, which are not the same artifacts",
        of_the_run.len(),
        by_tasks.len(),
        lowered.len()
    );
    Err(Fault::new(FaultReason::Impure, detail))
}

/// Whether two runs of a task ended alike: in the same answer, or both in a fault of the same reason.
fn same_answer(first: &Result<Digest, Fault>, second: &Result<Digest, Fault>) -> bool {
    match (first, second) {
        (Ok(first), Ok(second)) => first == second,
        (Err(first), Err(second)) => first.reason == second.reason,
        _ => false,
    }
}

/// How a task ended, for a fault's detail.
fn said(answer: &Result<Digest, Fault>) -> String {
    match answer {
        Ok(answer) => answer.to_string(),
        Err(fault) => format!("the fault {}", fault.reason),
    }
}

#[cfg(test)]
mod tests {
    use super::{Dependency, key};
    use wasm_rustc_digest::Digest;

    #[test]
    fn a_key_follows_what_the_answer_depends_on_and_not_the_order_it_is_listed_in() {
        // Catches the two ways a key goes wrong when a task comes to depend on more than one thing: a dependency
        // left out of the key (an answer found for a crate whose body changed), and a key that follows the order
        // the dependencies were listed in (the same task missed, and done again, for nothing but the order).
        let (program, task) = (Digest::of(b"program"), Digest::of(b"task"));
        let interface = Dependency { name: "interface", digest: Digest::of(b"interface") };
        let body = Dependency { name: "body", digest: Digest::of(b"body") };
        let edited = Dependency { name: "body", digest: Digest::of(b"edited body") };

        let both = [interface.clone(), body.clone()];
        let one = key(program, 1, task, &both);
        assert_eq!(one, key(program, 1, task, &[body, interface.clone()]));
        assert_ne!(one, key(program, 1, task, &[interface, edited]));
        assert_ne!(one, key(program, 1, task, &both[..1]));
        assert_ne!(one, key(program, 2, task, &both));
    }
}
