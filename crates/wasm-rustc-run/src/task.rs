//! Tasks: pieces of work a program does on what it has paused, each in an instance of its own, and the record the
//! runner keeps of each answer.
//!
//! A task's answer is remembered under a key, as a run's result is remembered under its program and input. The
//! key is a digest of the program, the pause, the task, and the task's dependencies: a list of names, each with
//! the digest of what the answer depended on under that name. Nothing reads the key apart: it is found or it is
//! not. Today every task depends on the whole input of the run it was forked from, so any change to the crate
//! gives every task of it a new key, and a task given another task's answer depends on that answer too. A task
//! that depends on less (the crate's interface and one body, say) names those in the same list, and the key and
//! the record are as they are now.
//!
//! The record is a line of the run log (`"event":"task"`): the key, the answer's digest, and the dependencies.
//! The answer is looked up by its key alone ([`crate::remembered`]), never in the log.
//!
//! Tasks are run today only where the runner's environment asks (`WASM_RUSTC_PAUSE_TASK`, with
//! `WASM_RUSTC_PAUSES`). `bodies` gives every paused program of a run in parts that task, twice. `units` lowers
//! the units a program paused with code generation started says it owes, each unit a task, and hands them to the
//! run, which lists them and lowers none ([`owed_units`], [`units`]). `checked` has tasks check the bodies of a
//! program paused after expansion and write what they worked out, and more tasks read that back against what
//! they work out themselves ([`checked`]). `handed` has tasks check the bodies of a crate large enough to be worth
//! it, once each, and hands what they wrote to the run, which takes from it what it would otherwise work out
//! ([`handed`]); a run that also pauses with code generation started has its units lowered as `units` does.
//!
//! The answers of one task at one pause must be the same artifact, and the same as the one remembered under the
//! key: a difference is the fault `Impure`. A task that faults has no answer, which is recorded
//! (`"event":"task-fault"`) and does not fail the run it was forked from: a run that is not handed every unit
//! lowers its units itself. Whether a run that took its units from tasks gave the result a whole run gives is the
//! check every run in parts has.

use crate::cores::{Core, Cores};
use crate::engine::{Limits, PROGRAM_STACK_BYTES, Stop, TaskRun};
use crate::log::RunLog;
use crate::parts::TASK_RUNS;
use crate::parts::Tasks;
use crate::remembered::Remembered;
use crate::snapshot::{Given, Paused};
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
    Blob, Bodies, BodiesTask, CheckBodiesTask, CheckGroupTask, CheckedBodies, CompareCheckedTask, ComparedChecked,
    CrateSize, ItemName, Kind, LowerUnitTask, LoweredUnits, OptimiseGroupTask, Ref, Tag, UnitIr, Units, frame, tag_of,
    unframe,
};
use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;
use wasmtime::{Engine, Module};

/// The number the analyse program gives its pause after expansion, where no body has been checked.
const AFTER_EXPANSION: i32 = 1;

/// The number the analyse program gives its pause with the crate's items checked, where no body has been checked
/// and a task need not check the items again.
const ITEMS_CHECKED: i32 = 4;

/// The number the analyse program gives its pause after analysis, where every body is checked and none is
/// optimised.
pub const AFTER_ANALYSIS: i32 = 2;

/// The number the analyse program gives its pause with code generation started, where the crate is split into
/// units and none is lowered.
pub const CODE_STARTED: i32 = 3;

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
        "units" => Ok(Tasks::UnitsAt(CODE_STARTED)),
        "checked" => Ok(Tasks::CheckedAt(AFTER_EXPANSION)),
        "handed" => Ok(Tasks::HandedAt(ITEMS_CHECKED)),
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
    let answers = [
        (BodiesTask::TAG, Bodies::TAG),
        (LowerUnitTask::TAG, UnitIr::TAG),
        (CheckBodiesTask::TAG, CheckedBodies::TAG),
        (CheckGroupTask::TAG, CheckedBodies::TAG),
        (OptimiseGroupTask::TAG, CheckedBodies::TAG),
        (CompareCheckedTask::TAG, ComparedChecked::TAG),
    ];
    answers.into_iter().find(|(task, _)| *task == kind).map(|(_, answer)| answer)
}

/// A task as it ended: its artifact's framed bytes, how its instance stopped, and its world.
pub type Ran = (Arc<[u8]>, Stop, Wasi);

/// The units a wave of tasks lowered, for the run that owes them.
pub enum Lowered {
    /// Every unit the program named, as the framed bytes of a `LoweredUnits`: the run is handed them.
    Every(Arc<[u8]>),
    /// Not every unit, or none was named: the run is handed nothing, and lowers what it owes itself.
    NotEvery,
}

/// The fewest units worth lowering by tasks: one unit gains nothing from an instance of its own, and costs
/// keeping the program.
pub const FEWEST_UNITS_FOR_TASKS: usize = 2;

/// The name of every unit the program of `world` says it owes, having paused with code generation started
/// (`/out/units`): none when it left no such list.
pub fn owed_units(world: &mut Wasi) -> Vec<String> {
    written(world, "out/units").and_then(|owed| unframe::<Units>(&owed).ok()).map_or_else(Vec::new, |owed| owed.names)
}

/// Lowers the units named `names` of the crate `kept` has paused with code generation started, each as a task of
/// its own, several at once: on the run's own core and on those `beside` it. Each task's instance gets a standard
/// error from `error`. Every task as it ended, in the order of `names`, and the lowered units for the run when
/// every one was lowered.
///
/// # Errors
///
/// The runner's own [`Fault`] when the kept program could not be given to an instance.
pub fn units(
    engine: &Engine,
    module: &Module,
    kept: &Paused,
    names: Vec<String>,
    limits: Limits,
    beside: Vec<Core>,
    error: impl Fn() -> Box<dyn Write + Send>,
) -> Result<(Vec<Ran>, Lowered), Fault> {
    let mut jobs = Vec::new();
    for name in names {
        jobs.push((framed(&LowerUnitTask { name })?, Vec::new(), error()));
    }
    // A unit's reference is the digest of the artifact its task wrote, taken on the thread that ran the task. A
    // task that wrote none leaves the run to lower its units itself.
    let unit = |(task, stop, mut world): Ran| {
        let exited = matches!(stop, Stop::Exited);
        let reference = digest_of_written(&mut world, "out/result").filter(|_| exited).map(Ref::<UnitIr>::new);
        ((task, stop, world), reference)
    };
    let (lowered, references): (Vec<Ran>, Vec<Option<Ref<UnitIr>>>) =
        each_on_threads(engine, module, kept, limits, jobs, beside, unit)?.into_iter().unzip();
    let references: Vec<Ref<UnitIr>> = references.into_iter().flatten().collect();
    let every_unit = !lowered.is_empty() && references.len() == lowered.len();
    let handed = if every_unit {
        Lowered::Every(framed(&LoweredUnits { units: references })?)
    } else {
        Lowered::NotEvery
    };
    Ok((lowered, handed))
}

/// The most groups the bodies of a crate are checked in.
const CHECKED_GROUPS: usize = 16;

/// The name, under `/in`, of the checked bodies a task that compares them is given.
const GIVEN_CHECKED: &str = "checked";

/// Checks the bodies of the crate `kept` has paused, in groups, and reads each group back. One task lists the
/// bodies. Each group of them is then checked by a task, as often as any task is run to see that its answers
/// agree, and what the first of those wrote is given to a task that reads it and compares it with what it works
/// out itself. Each task's instance gets a standard error from `error`. Every task as it ended, with what its
/// answer depended on beside the run's input: the listing, then each group's checks followed by its comparison.
/// A group whose check wrote nothing has no comparison. The tasks run on the run's own core and on the idle ones of
/// `cores`.
///
/// # Errors
///
/// The runner's own [`Fault`] when the kept program could not be given to an instance.
pub fn checked(
    engine: &Engine,
    module: &Module,
    kept: &Paused,
    limits: Limits,
    cores: &Arc<Cores>,
    error: impl Fn() -> Box<dyn Write + Send>,
) -> Result<Vec<(Ran, Vec<Dependency>)>, Fault> {
    let (listing, bodies) = listed_bodies(engine, module, kept, limits, error())?;
    let mut ran = vec![(listing, Vec::new())];
    if bodies.is_empty() {
        return Ok(ran);
    }

    let mut checks = Vec::new();
    for group in bodies.chunks(bodies.len().div_ceil(CHECKED_GROUPS)) {
        let task = framed(&CheckBodiesTask { bodies: group.to_vec() })?;
        for _ in 0..TASK_RUNS {
            checks.push((Arc::clone(&task), Vec::new(), error()));
        }
    }
    let with_answer = |(task, stop, mut world): Ran| {
        let answer = answer_written(&stop, &mut world);
        ((task, stop, world), answer)
    };
    let beside = cores.take_idle(checks.len().saturating_sub(1));
    let checks = each_on_threads(engine, module, kept, limits, checks, beside, with_answer)?;

    // What a group's first check wrote is what its comparison reads; the runs of one check agree or the run of
    // the program faults when its tasks are settled.
    let mut comparisons = Vec::new();
    let mut compared = Vec::new();
    for (group, runs) in checks.chunks(TASK_RUNS).enumerate() {
        let Some(checked) = &runs[0].1 else {
            continue;
        };
        let digest = Digest::of(checked);
        let task = framed(&CompareCheckedTask { checked: Ref::new(digest) })?;
        comparisons.push((task, vec![(GIVEN_CHECKED, Arc::clone(checked))], error()));
        compared.push((group, Dependency { name: GIVEN_CHECKED, digest }));
    }
    let beside = cores.take_idle(comparisons.len().saturating_sub(1));
    let comparisons = each_on_threads(engine, module, kept, limits, comparisons, beside, |ran| ran)?;

    let groups = checks.len() / TASK_RUNS;
    let mut checks = checks.into_iter().map(|(ran, _)| (ran, Vec::new()));
    let mut comparisons = compared.into_iter().zip(comparisons).peekable();
    for group in 0..groups {
        ran.extend(checks.by_ref().take(TASK_RUNS));
        let of_group = comparisons.next_if(|((of, _), _)| *of == group);
        ran.extend(of_group.map(|((_, checked), comparison)| (comparison, vec![checked])));
    }
    Ok(ran)
}

/// Lists the bodies of the crate `kept` has paused, by a task: the task as it ended, and the bodies it listed,
/// none when it listed none.
fn listed_bodies(
    engine: &Engine,
    module: &Module,
    kept: &Paused,
    limits: Limits,
    error: Box<dyn Write + Send>,
) -> Result<(Ran, Vec<ItemName>), Fault> {
    let listing = framed(&BodiesTask)?;
    let (stop, mut world) = kept.task(engine, module, &listing, &[], limits, error)?;
    let listed = answer_written(&stop, &mut world).and_then(|listed| unframe::<Bodies>(&listed).ok());
    let bodies = listed.map_or_else(Vec::new, |listed| listed.bodies);
    Ok(((listing, stop, world), bodies))
}

/// The framed bytes of an answer a task wrote.
pub type Written = Arc<[u8]>;

/// What the name, under `/in`, of each group of bodies handed to a run begins with: the group's number among
/// those handed follows.
pub const HANDED_CHECKED: &str = "checked-";

/// How many definitions a crate has for each task its bodies are checked by.
const DEFINITIONS_A_GROUP: u64 = 350;

/// The fewest groups worth checking a crate's bodies in. A task starts an instance, lowers the crate again and
/// works out for itself what a whole compilation works out once about the crate's items, before it checks one
/// body: with few groups each task's share of the bodies saves less than that costs.
const FEWEST_GROUPS: usize = 6;

/// How many definitions the program of `world` says its crate has so far, having paused (`/out/size`): none
/// when it left no size.
pub fn crate_definitions(world: &mut Wasi) -> u64 {
    let left = written(world, "out/size").and_then(|size| unframe::<CrateSize>(&size).ok());
    left.map_or(0, |size| size.definitions)
}

/// The runner's own environment variable giving the number of groups every crate's bodies are checked in, whatever
/// the crate's size: for checking that crates too small to be worth tasks give the same result with them.
const GROUPS_VARIABLE: &str = "WASM_RUSTC_HANDED_GROUPS";

/// How many groups the environment says every crate's bodies are checked in: none when it does not say.
pub fn groups_said() -> Option<u64> {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    env::var(GROUPS_VARIABLE).ok().and_then(|said| said.parse::<u64>().ok())
}

/// The most groups the bodies of a crate of `definitions` definitions are worth checking in by tasks, given the
/// cores for them: none for a crate too small to be worth the fewest.
pub fn groups_worth(definitions: u64) -> usize {
    let groups = usize::try_from(definitions / DEFINITIONS_A_GROUP).unwrap_or(usize::MAX).min(CHECKED_GROUPS);
    if groups < FEWEST_GROUPS {
        return 0;
    }
    groups
}

/// Checks the bodies of the crate `kept` has paused, in `groups` groups, for the run that goes on. Each group is
/// checked by a task, once, which finds its own bodies: whether a run that takes what they wrote gives the result
/// a whole run gives is the check every run in parts has. The tasks run on the run's own core and on those
/// `beside` it. Each task's instance gets a standard error from
/// `error`. Every task as it ended, and what each wrote, in the order of the groups. When any task has no answer
/// the run is handed nothing, and checks every body itself: a task without an answer most often met an error, and
/// a compilation that fails is to say what a whole run says.
///
/// # Errors
///
/// The runner's own [`Fault`] when the kept program could not be given to an instance.
pub fn handed(
    engine: &Engine,
    module: &Module,
    kept: &Paused,
    tasks: Vec<Arc<[u8]>>,
    limits: Limits,
    beside: Vec<Core>,
    error: impl Fn() -> Box<dyn Write + Send>,
) -> Result<(Vec<Ran>, Vec<Written>), Fault> {
    let checks = tasks.into_iter().map(|task| (task, Vec::new(), error())).collect();
    let with_answer = |(task, stop, mut world): Ran| {
        let answer = answer_written(&stop, &mut world);
        ((task, stop, world), answer)
    };
    let (ran, written): (Vec<Ran>, Vec<Option<Written>>) =
        each_on_threads(engine, module, kept, limits, checks, beside, with_answer)?.into_iter().unzip();
    let every_group_answered = written.iter().all(Option::is_some);
    if !every_group_answered {
        return Ok((ran, Vec::new()));
    }
    Ok((ran, written.into_iter().flatten().collect()))
}

/// What the tasks of a crate's bodies do for the run that goes on. The run pauses twice for them: where no body
/// has been looked at, and after its analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wave {
    /// At the first pause: each task checks its group's bodies, as far as their MIR with drops elaborated, which
    /// no other body's MIR goes into.
    Checks,
    /// At the second: each task optimises its group's bodies. Optimised MIR has the MIR of what it calls inlined,
    /// and by then the run holds every body's MIR, so a task builds nothing a first-wave task built.
    Optimises,
}

impl Wave {
    /// The wave's tasks when the crate's bodies are split into `groups` groups, one to a group, each as the framed
    /// bytes of its artifact.
    ///
    /// # Errors
    ///
    /// The runner's own [`Fault`] when a task cannot be framed.
    pub fn tasks(self, groups: u64) -> Result<Vec<Arc<[u8]>>, Fault> {
        let task = |group: u64| match self {
            Self::Checks => framed(&CheckGroupTask { group, groups }),
            Self::Optimises => framed(&OptimiseGroupTask { group, groups }),
        };
        (0..groups).map(task).collect()
    }

    /// What the name of each answer handed to the run starts with, beside the run's input.
    pub const fn handed_as(self) -> &'static str {
        match self {
            Self::Checks => HANDED_CHECKED,
            Self::Optimises => "optimised-",
        }
    }
}

/// The framed bytes of the answer a task that stopped as `stop` says wrote in `world`: none when it did not
/// exit cleanly or wrote none.
fn answer_written(stop: &Stop, world: &mut Wasi) -> Option<Arc<[u8]>> {
    let exited = matches!(stop, Stop::Exited);
    written(world, "out/result").filter(|_| exited).map(Arc::from)
}

/// A task to run: its artifact's framed bytes, what it is given beside them, and its instance's standard error.
type Job = (Arc<[u8]>, Vec<Given>, Box<dyn Write + Send>);

/// Runs each of `jobs` on the program `kept`, each in an instance of its own, several at once: what `finish` makes
/// of every task as it ended, on the thread that ran it, in the order of `jobs`. An instance shares nothing with
/// another that either can change, so the order the tasks end in changes no answer.
///
/// The tasks are taken in turn by this thread, on the core the paused run holds and has no use for while it waits
/// for them, and by a thread for each core of `beside`, which gives its core back as soon as no task is left to
/// take. With no core beside the run's own the tasks are done one after another here.
///
/// # Errors
///
/// The runner's own [`Fault`] when a thread cannot be started, a task's thread panics, or the kept program
/// cannot be given to an instance.
fn each_on_threads<T: Send>(
    engine: &Engine,
    module: &Module,
    kept: &Paused,
    limits: Limits,
    jobs: Vec<Job>,
    beside: Vec<Core>,
    finish: impl Fn(Ran) -> T + Sync,
) -> Result<Vec<T>, Fault> {
    let tasks = jobs.len();
    let waiting: Mutex<Vec<(usize, Job)>> = Mutex::new(jobs.into_iter().enumerate().rev().collect());
    let done: Mutex<Vec<(usize, Result<T, Fault>)>> = Mutex::new(Vec::new());

    let work = || {
        loop {
            let next = waiting.lock().map_or(None, |mut waiting| waiting.pop());
            let Some((index, (task, given, error))) = next else {
                return;
            };
            let ran = kept.task(engine, module, &task, &given, limits, error);
            let ran = ran.map(|(stop, world)| finish((task, stop, world)));
            if let Ok(mut done) = done.lock() {
                done.push((index, ran));
            }
        }
    };
    let work = &work;
    let started: Result<(), Fault> = thread::scope(|scope| {
        for core in beside {
            let builder = thread::Builder::new().name("task".to_string()).stack_size(PROGRAM_STACK_BYTES);
            let on_its_core = move || {
                work();
                drop(core);
            };
            builder
                .spawn_scoped(scope, on_its_core)
                .map_err(|error| Fault::runner(format!("starting a task's thread: {error}")))?;
        }
        work();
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

/// The digest of the file a program wrote at `path` in `world`: none when there is no such file.
fn digest_of_written(world: &mut Wasi, path: &str) -> Option<Digest> {
    let files = world.files_mut();
    let node = files.find(Files::ROOT, path).ok()?;
    files.written(node).ok().map(|bytes| Digest::of(bytes))
}

/// What a task that has no answer said of why, at `/out/fault` in `world` (text, as a `Blob`), to follow a fault's
/// detail: nothing when it left none.
fn why_no_answer(world: &mut Wasi) -> String {
    /// The most of it that a line of the run log keeps.
    const KEPT_CHARACTERS: usize = 1600;
    let said = written(world, "out/fault").and_then(|framed| unframe::<Blob>(&framed).ok());
    let Some(Blob(said)) = said else {
        return String::new();
    };
    let said = String::from_utf8_lossy(&said);
    let line: String = said.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(KEPT_CHARACTERS).collect();
    format!(": {line}")
}

/// Checks and records what the tasks of one run left, which waited `tasks_millis` for them. The answers of one
/// task at one pause must be one artifact, and the one remembered under the task's key if one is. Every answer,
/// which the run's own result may refer to.
///
/// # Errors
///
/// The fault `Impure` when two runs of a task from one kept program differ, or an answer differs from the one
/// remembered; the runner's own [`Fault`] when the log cannot be written, or what is remembered read or written.
pub fn settle(
    store: &Store,
    request: &Request,
    view: &View,
    closure: &BTreeSet<Digest>,
    runs: Vec<TaskRun>,
    tasks_millis: u64,
) -> Result<BTreeSet<Digest>, Fault> {
    if runs.is_empty() {
        return Ok(BTreeSet::new());
    }
    let log = RunLog::of(store);
    let mut answered: Vec<Answered> = Vec::new();
    for TaskRun { pause, task, stop, mut wasi, dependencies: beside_input } in runs {
        let why = why_no_answer(&mut wasi);
        let answer = match (stop, answer_kind(&task)) {
            (Stop::Exited, Some(kind)) => check::accept(store, view.left(wasi.into_files()), closure, kind),
            (Stop::Exited, None) => Err(Fault::runner("a task of a kind the runner does not know the answer of")),
            (Stop::Fault(fault), _) => Err(Fault::new(fault.reason, format!("{}{why}", fault.detail))),
        };
        let lowers = tag_of(&task).is_ok_and(|kind| kind == LowerUnitTask::TAG);
        let dependencies = dependencies_of(request).into_iter().chain(beside_input).collect();
        answered.push(Answered { pause, task: Digest::of(&task), lowers, answer, dependencies });
    }

    let key_of = |answered: &Answered| key(request.program, answered.pause, answered.task, &answered.dependencies);
    let keys: BTreeSet<Digest> = answered.iter().map(key_of).collect();
    let kept = Remembered::of(store);
    let remembered = kept.answers(&keys).map_err(Fault::runner)?;

    for same_task in answered.chunk_by(|first, second| (first.pause, first.task) == (second.pause, second.task)) {
        let Answered { pause, task, answer: first, dependencies, .. } = &same_task[0];
        let key = key_of(&same_task[0]);
        if let Some(other) = same_task.iter().find(|other| !same_answer(first, &other.answer)) {
            let detail = format!("the task at pause {pause} gave {} and then {}", said(first), said(&other.answer));
            return Err(Fault::new(FaultReason::Impure, detail));
        }

        match first {
            Ok(answer) => {
                if let Some(remembered) = remembered.get(&key).filter(|remembered| *remembered != answer) {
                    let detail =
                        format!("the task at pause {pause} gave {answer} and the answer remembered is {remembered}");
                    return Err(Fault::new(FaultReason::Impure, detail));
                }
                log.task(request, *pause, *task, key, *answer, dependencies).map_err(Fault::runner)?;
                kept.keep_answer(key, *answer).map_err(Fault::runner)?;
            }
            Err(fault) => log.task_fault(request, *pause, *task, key, fault).map_err(Fault::runner)?,
        }
    }

    // The units of a run are lowered by tasks when every lowering task answered.
    let lowering: Vec<&Answered> = answered.iter().filter(|answered| answered.lowers).collect();
    let every_unit = !lowering.is_empty() && lowering.iter().all(|task| task.answer.is_ok());
    if every_unit {
        log.units_by_tasks(request, lowering.len(), tasks_millis).map_err(Fault::runner)?;
    }
    Ok(answered.iter().filter_map(|task| task.answer.as_ref().ok()).copied().collect())
}

/// One task of a run as it was answered.
struct Answered {
    pause: i32,
    /// The digest of the task's artifact.
    task: Digest,
    /// Whether the task lowers a unit.
    lowers: bool,
    answer: Result<Digest, Fault>,
    /// What the answer depended on: the run's input, and whatever else the task was given.
    dependencies: Vec<Dependency>,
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
