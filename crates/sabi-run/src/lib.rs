//! The program runner of contracts v1: runs one program module on one input artifact under embedded Wasmtime, with exactly the directories `contracts/README.md` lists, checks what the program left, moves it into
//! the store, and records the run.
//!
//! A run whose `(program, input)` already has a remembered result is not repeated. A fault produces nothing and is
//! never remembered.

mod check;
mod compiled_file;
mod cores;
mod engine;
mod exec;
#[cfg(target_os = "linux")]
mod hugepages;
mod link_profile;
mod log;
mod measure;
#[cfg(target_os = "linux")]
mod memory_file;
mod parts;
mod profile;
mod remembered;
mod snapshot;
mod task;
mod view;
mod wasi;
#[cfg(test)]
mod wasm_bytes;

pub use log::{RunLog, json_text};

pub use cores::{Among, Core, Cores, Priority};
pub use engine::{Load, command_flags, settings as engine_settings};
pub use exec::{CommandEnd, CommandOutcome, ProbeEngine, ProbeOutcome, exec_command};
pub use link_profile::link_profile;
pub use measure::{Counted, Measured, Profiled, Timed, Window, measure_command, profile_command, time_command};
pub use profile::Function as ProfiledFunction;

use engine::{Finished, Limits, Said, Stop, Took};
use parts::Entry;
use remembered::Remembered;
use sabi_contracts::Tag;
use sabi_digest::Digest;
use sabi_store::{Store, StoreError};
use sabi_wasi::expansion::EXPANSION_FUEL;
use snapshot::Second;
use std::collections::BTreeSet;
use std::env;
use std::fmt;
use std::io;
use std::time::Instant;

/// One run asked of the runner.
#[derive(Debug, Clone, Copy)]
pub struct Request {
    /// The digest of the program's `Module` artifact.
    pub program: Digest,
    /// The digest of the root input artifact.
    pub input: Digest,
    /// The kind the program's root result must be.
    pub result_kind: Tag,
    /// The most fuel the run may burn: none for no bound.
    pub fuel: Option<u64>,
    /// The most bytes the run's memory may grow to: none for no bound.
    pub memory_limit_bytes: Option<u64>,
}

/// How the runner treats what it already knows about a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Answer with the result remembered when the pair has run before.
    Remembered,
    /// Run it even if a result is remembered.
    Fresh,
    /// Run it twice from scratch and fault with `Impure` when the two results differ.
    Twice,
}

/// Why a run produced nothing. The names are those of `contracts/README.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultReason {
    /// The store does not hold the program.
    ProgramMissing,
    /// The store does not hold the input, or part of its closure.
    InputMissing,
    /// The input, or an artifact in its closure, is of a kind these contracts do not list or was written before its
    /// kind changed in place: it belongs to another revision of the contracts.
    InputKind,
    /// The module does not validate or does not instantiate.
    ProgramInvalid,
    /// The module trapped.
    Trapped,
    /// The fuel given ran out.
    OutOfFuel,
    /// The memory bound given was reached.
    OutOfMemory,
    /// A non-zero exit status.
    Failed,
    /// The program wrote no result.
    ResultMissing,
    /// The result is not of the kind declared.
    ResultKind,
    /// A staged file is not named by the digest of its bytes, or does not decode as its kind.
    StagedName,
    /// The result reaches a reference to an artifact that is neither staged nor in the input's closure.
    DanglingRef,
    /// A staged artifact that the result does not reach.
    OrphanStaged,
    /// Two runs of the same program on the same input gave different results.
    Impure,
    /// The runner itself could not do its work: the file system or the engine binary refused.
    Runner,
}

impl fmt::Display for FaultReason {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, out)
    }
}

/// A run that produced nothing, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    /// The reason, as the contract names it.
    pub reason: FaultReason,
    /// What a person needs to see to act on it.
    pub detail: String,
    /// The size in bytes the program's memory had reached when it stopped. `None` when the fault came before the
    /// program ran, or is the runner's own.
    pub memory_bytes: Option<u64>,
}

impl Fault {
    pub(crate) fn new(reason: FaultReason, detail: impl Into<String>) -> Self {
        Self { reason, detail: detail.into(), memory_bytes: None }
    }

    /// This fault, of a program that had grown its memory to `memory_bytes` when it stopped.
    pub(crate) fn of_a_program_at(self, memory_bytes: u64) -> Self {
        Self { memory_bytes: Some(memory_bytes), ..self }
    }

    /// A fault of the runner's own, from a store or file system error.
    pub(crate) fn runner(error: impl fmt::Display) -> Self {
        Self::new(FaultReason::Runner, error.to_string())
    }
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The program ran and its result is in the store.
    Transition {
        /// The digest of the root result.
        result: Digest,
        /// How long the program took, compiling excluded.
        wall_millis: u64,
        /// The size in bytes the program's memory had reached when it ended. A WASM memory never shrinks, so this
        /// is the run's peak.
        memory_bytes: u64,
    },
    /// The pair had run before; this is the result recorded then.
    Memoized {
        /// The digest of the root result.
        result: Digest,
    },
    /// The run produced nothing.
    Fault(Fault),
}

/// One run that produced a result.
pub(crate) struct Ran {
    /// The digest of the root result.
    pub result: Digest,
    /// How long the program took, loading excluded.
    pub wall_millis: u64,
    /// The size in bytes the program's memory had reached when it ended.
    pub memory_bytes: u64,
    /// How the program's compiled form was come by.
    pub load: Load,
    /// How the program's state was come by.
    pub start: Start,
    /// How the run was driven: whole, or in parts.
    pub entry: Entry,
}

/// How a run's program state began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Start {
    /// A fresh instance, from `_start`.
    Fresh,
    /// The snapshot of the named library set, from its second step.
    Snapshot(Digest),
}

/// Runs `request` against `store` and records how it ended: a run that is part of no build, with cores of its own.
#[must_use]
pub fn run(store: &Store, request: &Request, mode: Mode) -> Outcome {
    run_among(store, request, mode, &Among::alone())
}

/// Runs `request` against `store` and records how it ended, as one of the runs of a build. The run holds one of
/// the build's cores while its program runs, and waits for it as `among` says; a paused program's tasks run on
/// that core and on the build's idle ones.
#[must_use]
pub fn run_among(store: &Store, request: &Request, mode: Mode, among: &Among) -> Outcome {
    let log = RunLog::of(store);
    let kept = Remembered::of(store);
    // A run in parts is there to be compared with the result remembered, never to be answered with it.
    let in_parts = parts::asked();
    let consults_kept = mode == Mode::Remembered || in_parts;
    let remembered = if consults_kept {
        match kept.result(request.program, request.input) {
            Ok(remembered) => remembered,
            Err(error) => return Outcome::Fault(Fault::runner(error)),
        }
    } else {
        None
    };
    if !in_parts
        && let Some(result) = remembered
        && store.holds_whole(result)
    {
        let recorded = log.memoized(request, result);
        return recorded.map_or_else(|error| Outcome::Fault(Fault::runner(error)), |()| Outcome::Memoized { result });
    }

    let started = Instant::now();
    let attempt = attempt(store, request, mode, among);
    let elapsed_millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let attempt = attempt.and_then(|ran| same_as_remembered(ran, remembered));
    let (outcome, recorded) = match attempt {
        Ok(ran) => {
            let outcome = Outcome::Transition {
                result: ran.result,
                wall_millis: ran.wall_millis,
                memory_bytes: ran.memory_bytes,
            };
            // The log first: what is remembered is always something the log shows.
            let logged = log.transition(request, &ran);
            (outcome, logged.and_then(|()| kept.keep_result(request.program, request.input, ran.result)))
        }
        Err(fault) => {
            let recorded = log.fault(request, &fault, elapsed_millis);
            (Outcome::Fault(fault), recorded)
        }
    };
    match recorded {
        Ok(()) => outcome,
        Err(error) => Outcome::Fault(Fault::runner(error)),
    }
}

/// A run in parts that gave another result than the one remembered for its program and input is a fault: the program
/// does not pause and go on cleanly. Every other run passes.
fn same_as_remembered(ran: Ran, remembered: Option<Digest>) -> Result<Ran, Fault> {
    match remembered {
        Some(remembered) if ran.entry.is_in_parts() && remembered != ran.result => {
            let detail = format!("taken in parts it gave {} and the result remembered is {remembered}", ran.result);
            Err(Fault::new(FaultReason::Impure, detail))
        }
        _ => Ok(ran),
    }
}

/// How a program's compiled form is come by, without running it: for the experiment's timings.
///
/// # Errors
///
/// The [`Fault`] when the store does not hold the program, or the module is not valid.
pub fn load(store: &Store, program: Digest, fuel: Option<u64>, forget: bool) -> Result<Load, Fault> {
    let limits = Limits { fuel, memory_limit_bytes: None };
    if !store.has(program) {
        return Err(Fault::new(FaultReason::ProgramMissing, format!("the store does not hold {program}")));
    }
    if forget {
        engine::forget_compiled(store, program)?;
    }
    let framed = || store.get(program).map_err(|error| missing(FaultReason::ProgramMissing, &error));
    let kind = engine::EngineKind::OnDemand;
    engine::compiled(store, &engine::engine(limits)?, kind, program, framed, limits).map(|(_, load)| load)
}

/// One or two runs from scratch, as `mode` asks.
fn attempt(store: &Store, request: &Request, mode: Mode, among: &Among) -> Result<Ran, Fault> {
    let _core = among.cores.take(among.priority);
    let first = once(store, request, among)?;
    if mode != Mode::Twice {
        return Ok(first);
    }

    let second = once(store, request, among)?;
    if first.result != second.result {
        let detail = format!("the first run gave {} and the second {}", first.result, second.result);
        return Err(Fault::new(FaultReason::Impure, detail));
    }
    Ok(first)
}

/// One run from scratch. A run that took anything its tasks worked out and whose compilation failed is thrown away
/// and run again whole, and the whole run's outcome is the run's: an error can say something that depends on how
/// much work came before it (the number of an allocation), and taking work from tasks changes that. So is a run
/// whose program says its result is not a whole run's. The time of the run thrown away is counted with the whole
/// run's.
fn once(store: &Store, request: &Request, among: &Among) -> Result<Ran, Fault> {
    match from_a_snapshot_or_fresh(store, request, Driven::AsAsked, among) {
        Err(Unfinished::NotAsWhole { wall_millis }) => {
            RunLog::of(store).whole_again(request).map_err(Fault::runner)?;
            let whole =
                from_a_snapshot_or_fresh(store, request, Driven::Whole, among).map_err(Unfinished::into_fault)?;
            Ok(Ran { wall_millis: whole.wall_millis.saturating_add(wall_millis), ..whole })
        }
        ended => ended.map_err(Unfinished::into_fault),
    }
}

fn mount_macro_host(
    store: &Store,
    closure: &BTreeSet<Digest>,
    limits: Limits,
    wasi: &mut wasi::Wasi,
) -> Result<(), Fault> {
    if env::var_os("SABI_MACRO_INTERP").is_some_and(|value| !value.is_empty() && value != "0") {
        return Ok(());
    }
    // An expansion has a bound of its own, as it has in the interpreter: a macro that never ends is stopped and
    // reported on its invocation, where the run would otherwise never end.
    let fuel = limits.fuel.map_or(EXPANSION_FUEL, |fuel| fuel.min(EXPANSION_FUEL));
    let limits = Limits { fuel: Some(fuel), ..limits };
    let macro_engine = engine::cached_engine(engine::EngineKind::OnDemand, limits)?;
    let macro_store_root = store.root().to_path_buf();
    let macro_closure = closure.clone();
    let loader_engine = macro_engine.clone();
    let macro_host = wasi::WasmtimeMacroHost::new(wasi::MacroHostConfig {
        engine: macro_engine,
        load_module: Box::new(move |digest_bytes| {
            let digest = Digest::from_bytes(digest_bytes);
            if !macro_closure.contains(&digest) {
                return Err(format!("macro program {digest} is not in this run's input closure"));
            }
            let local_store = Store::at(&macro_store_root);
            let framed = || local_store.get(digest).map_err(|error| missing(FaultReason::ProgramMissing, &error));
            engine::cached_compiled(&local_store, engine::EngineKind::OnDemand, &loader_engine, digest, framed, limits)
                .map(|(compiled, _)| compiled)
                .map_err(|fault| fault.detail)
        }),
        memory_limit_bytes: limits.memory_limit_bytes.and_then(|bytes| usize::try_from(bytes).ok()),
        fuel_limit: limits.fuel,
        thread_stack_bytes: Some(engine::PROGRAM_STACK_BYTES),
        stderr_factory: None,
    })
    .map_err(Fault::runner)?;
    wasi.files_mut().place_device(wasi::Files::ROOT, wasi::MACRO_HOST_PATH, Box::new(macro_host));
    Ok(())
}

/// One run from scratch, driven as `driven` says. A run that began from a library-set snapshot and stopped on a
/// bound of fuel or memory is run again fresh, and the fresh run's outcome is the run's: the snapshot's first step
/// read and checked every library of the set, where a fresh run reads only those the crate loads, so a bound can
/// fall inside work the fresh run never does. Every other fault of a run from a snapshot is the run's, and is never
/// run again.
#[allow(clippy::print_stderr, reason = "the runner's own note of a run begun again, which a reader counts")]
fn from_a_snapshot_or_fresh(
    store: &Store,
    request: &Request,
    driven: Driven,
    among: &Among,
) -> Result<Ran, Unfinished> {
    match begun(store, request, Begin::FromSnapshot, driven, among) {
        Err(Unfinished::Bound { set, fault }) => {
            let (program, input, reason) = (request.program, request.input, fault.reason);
            eprintln!("sabi-run: retried fresh reason={reason} snapshot={set} program={program} input={input}");
            RunLog::of(store).retried(request, set, &fault).map_err(Fault::runner)?;
            begun(store, request, Begin::Fresh, driven, among)
        }
        ended => ended,
    }
}

/// How a run is driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Driven {
    /// As the runner's environment asks: whole, or in parts, with the tasks it names.
    AsAsked,
    /// Whole, whatever the environment asks.
    Whole,
}

/// Where a run's program state may begin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Begin {
    /// From the snapshot of a library set, when the runner's environment names one within the input's libraries.
    FromSnapshot,
    /// From a fresh instance, whatever the environment names.
    Fresh,
}

/// A run that produced nothing.
enum Unfinished {
    /// The run's fault.
    Fault(Fault),
    /// A run from the snapshot of `set` reached a bound of fuel or memory, which a fresh run may not reach.
    Bound { set: Digest, fault: Fault },
    /// What the run left, after this long, cannot be taken for what a whole run leaves, and is thrown away: it took
    /// something its tasks worked out and its compilation failed, or its program said so itself.
    NotAsWhole { wall_millis: u64 },
}

impl From<Fault> for Unfinished {
    fn from(fault: Fault) -> Self {
        Self::Fault(fault)
    }
}

impl Unfinished {
    fn into_fault(self) -> Fault {
        match self {
            Self::Fault(fault) | Self::Bound { fault, .. } => fault,
            Self::NotAsWhole { .. } => Fault::runner("a run driven whole is to be run whole again"),
        }
    }
}

/// One run from scratch, begun as `begin` allows and driven as `driven` says: build the view, run the module, check
/// what it left, and move it into the store. The program's command line is the one argument the contract gives.
fn begun(store: &Store, request: &Request, begin: Begin, driven: Driven, among: &Among) -> Result<Ran, Unfinished> {
    if !store.has(request.program) {
        let detail = format!("the store does not hold {}", request.program);
        return Err(Fault::new(FaultReason::ProgramMissing, detail).into());
    }
    let closure = store.closure(request.input).map_err(|error| missing(FaultReason::InputMissing, &error))?;

    let limits = Limits { fuel: request.fuel, memory_limit_bytes: request.memory_limit_bytes };
    let tasks = task::asked()?;
    let engine_kind = if parts::asked_to_keep(&tasks) {
        engine::EngineKind::Kept
    } else if matches!(begin, Begin::FromSnapshot) && snapshot::sets_asked() {
        engine::EngineKind::OnDemand
    } else {
        engine::EngineKind::Pooled
    };
    let engine = engine::cached_engine(engine_kind, limits)?;
    let framed = || store.get(request.program).map_err(|error| missing(FaultReason::ProgramMissing, &error));
    let (module, load) = engine::cached_compiled(store, engine_kind, &engine, request.program, framed, limits)?;
    let entry = match driven {
        Driven::AsAsked => parts::entry_for(&module, tasks, &among.cores)?,
        Driven::Whole => Entry::Whole,
    };
    if entry.keeps() {
        snapshot::keeps_every_global(store, &module, request.program)?;
    }

    let (output, error) = RunLog::of(store).output_files(request).map_err(Fault::runner)?;
    let session_error = error.try_clone().map_err(Fault::runner)?;
    let streams: view::Streams = (Box::new(io::empty()), Box::new(output), Box::new(error));
    let (view, mut wasi) = view::View::build(store, request.input, &closure, streams)?;
    // The runner's own environment, never the program's: a traced run lists its preview 1 calls on its standard error.
    if env::var_os("SABI_TRACE_WASI").is_some() {
        wasi.trace_calls();
    }

    // A macro program this run starts writes its standard error into the same file as the run's own.
    wasi.error_for_sessions(Box::new(move || match session_error.try_clone() {
        Ok(file) => Box::new(file),
        Err(_) => Box::new(io::sink()),
    }));

    mount_macro_host(store, &closure, limits, &mut wasi)?;

    let started = Instant::now();
    let snapshot = match begin {
        Begin::FromSnapshot => snapshot::for_run(store, &engine, &module, request.program, request.input, limits),
        Begin::Fresh => None,
    };
    let (start, finished) = match snapshot {
        Some(snapshot) => {
            let set = snapshot.set();
            match snapshot::run(&engine, &module, snapshot, wasi, limits, entry.clone())? {
                Second::Stopped(finished) => (Start::Snapshot(set), finished),
                Second::Bound(fault) => return Err(Unfinished::Bound { set, fault }),
            }
        }
        None => (Start::Fresh, engine::run(&engine, &module, wasi, limits, entry.clone())?),
    };
    let Finished { stop, mut wasi, memory_bytes, tasks, tasks_millis, took, said } = finished;
    let wall_millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    wasi.note_trace();
    if let Stop::Fault(fault) = stop {
        return Err(fault.of_a_program_at(memory_bytes).into());
    }

    // What the run's tasks answered is in the store before the run's own result is checked: the result of a run
    // that took its units from tasks refers to their answers.
    let answers = task::settle(store, request, &view, &closure, tasks, tasks_millis)?;
    let known: BTreeSet<Digest> = closure.union(&answers).copied().collect();
    let left = view.left(wasi.into_files());
    let failed_on_what_it_took = took == Took::FromTasks && check::failed_to_compile(&left);
    let not_as_whole = said == Said::NotAsWhole || failed_on_what_it_took;
    if not_as_whole {
        return Err(Unfinished::NotAsWhole { wall_millis });
    }
    let result = check::accept(store, left, &known, request.result_kind)?;
    Ok(Ran { result, wall_millis, memory_bytes, load, start, entry })
}

/// A store error while fetching the program or the input: missing as the contract names it, else the runner's own.
fn missing(reason: FaultReason, error: &StoreError) -> Fault {
    match error {
        StoreError::Missing(_) => Fault::new(reason, error.to_string()),
        _ if error.is_other_contracts() => Fault::new(FaultReason::InputKind, error.to_string()),
        _ => Fault::runner(error),
    }
}
