//! A library-set snapshot of a two-step program: the state analyse is in once it has read and checked the
//! metadata of a library set, kept beside the store, and given to a fresh instance for each crate.
//!
//! The program exports two entries. [`PREPARE`] runs on a world whose `/in/input` is a `LibrarySet`: it reads
//! and checks the set's metadata, keeps it in the program's memory, and returns, so nothing is on the program's
//! stack. The runner then keeps what the program's state is: its memory (the 4 KiB pages that differ from a fresh
//! instance's, and its size), its exported mutable globals, and the fuel it burned. A run on a crate's world
//! instantiates the module afresh, gives it that state, and calls [`MAIN`], the program's `main`, which reads the
//! crate's input as a fresh run does and finds the set's metadata already read.
//!
//! The runner keeps a snapshot for each set its environment names (`WASM_RUSTC_SNAPSHOT_SETS`), and starts a run
//! from one only when that set is wholly within the run's own libraries.
//!
//! The state is a function of the program, the set, the runner's preview 1 answers and the engine's settings only,
//! so the file is named by all of them. It is a cache: a run whose snapshot cannot be made runs fresh.
//!
//! The module must keep everything else of its state where the runner can see it: every mutable global exported,
//! and its tables never written (it has no `table.set`, `table.grow`, `table.fill`, `table.init` or `table.copy`).
//! The first is checked here; the second is a property of the module checked when it is built.

mod file;
mod globals;
#[cfg(target_os = "linux")]
mod image;
mod paused;
mod restore;
#[cfg(test)]
mod tests;

pub use file::{Kept, Snapshot};
pub use paused::{Given, Paused, TASK, place_beside_input};

use crate::engine::{self, Ended, Finished, Limits, State, Stop};
use crate::parts::{self, Entry};
use crate::view::{Streams, View};
use crate::wasi::{self, Files, Wasi};
use crate::{Fault, FaultReason};
use restore::Restore;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io;
use std::process;
use std::time::Instant;
use wasm_rustc_contracts::{AnalyseInput, LibrarySet, unframe};
use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;
use wasmtime::{Engine, Instance, Linker, Module, Mutability, Val};

/// The first step's entry.
pub const PREPARE: &str = "rp_analyse_prepare";

/// The second step's entry: the program's `main`, as `_start` calls it.
pub const MAIN: &str = "__main_void";

/// The runner's own environment variable naming the library sets to keep snapshots of, by digest, separated by
/// commas: in a pipeline, the sysroot sets its programs files name.
const SETS_VARIABLE: &str = "WASM_RUSTC_SNAPSHOT_SETS";

/// Whether the runner's environment asks to start runs from a library-set snapshot.
#[must_use]
pub fn sets_asked() -> bool {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    env::var_os(SETS_VARIABLE).is_some()
}

/// The unit the memory is compared and kept in.
const PAGE_BYTES: usize = 4096;

/// A wasm page.
const WASM_PAGE_BYTES: u64 = 65_536;

/// The snapshot for a run of `module` on `input`: when the module has two steps and a set the runner's environment
/// names is wholly within the libraries of the input (an `AnalyseInput`), the largest such set's snapshot, read
/// from beside the store or made now. `None` means the run is fresh: no set named or none within the input's, a
/// module of one step, or a snapshot that could not be made (said on the runner's standard error).
///
/// Which set is chosen decides only how much of the input's metadata the first step has already read: the program
/// serves a library from the snapshot only when its metadata digest is one the first step checked.
#[allow(clippy::print_stderr, reason = "the runner's own note: a run without its snapshot is still a run")]
pub fn for_run(
    store: &Store,
    engine: &Engine,
    module: &Module,
    program: Digest,
    input: Digest,
    limits: Limits,
) -> Option<Snapshot> {
    #[allow(clippy::disallowed_methods)] // the runner's own setting, never the program's
    let named = env::var(SETS_VARIABLE).ok()?;
    let two_steps = module.get_export(PREPARE).is_some() && module.get_export(MAIN).is_some();
    if !two_steps {
        return None;
    }
    let sets: Vec<Digest> = named.split(',').filter_map(|text| Digest::from_hex(text.trim())).collect();
    let set = within(store, input, &sets)?;
    match kept_or_made(store, engine, module, program, set, limits) {
        Ok(snapshot) => Some(snapshot),
        Err(fault) => {
            eprintln!("wasm-rustc-run: no snapshot of {program} for {set}: {} {}", fault.reason, fault.detail);
            None
        }
    }
}

/// Of `sets`, the one of most libraries whose every library's metadata is among those of the input's set.
fn within(store: &Store, input: Digest, sets: &[Digest]) -> Option<Digest> {
    let metadata_of = |set: Digest| -> Option<BTreeSet<Digest>> {
        let set: LibrarySet = unframe(&store.get(set).ok()?).ok()?;
        Some(set.libraries.iter().map(|library| library.metadata.digest()).collect())
    };
    let input: AnalyseInput = unframe(&store.get(input).ok()?).ok()?;
    let available = metadata_of(input.libraries.digest())?;
    let within = sets.iter().filter_map(|set| Some((*set, metadata_of(*set)?)));
    let within = within.filter(|(_, wanted)| wanted.is_subset(&available));
    within.max_by_key(|(_, wanted)| wanted.len()).map(|(set, _)| set)
}

#[allow(clippy::print_stderr, reason = "the runner's own note of a cache entry made, outside the run log")]
fn kept_or_made(
    store: &Store,
    engine: &Engine,
    module: &Module,
    program: Digest,
    set: Digest,
    limits: Limits,
) -> Result<Snapshot, Fault> {
    let directory = store.root().join(".snapshots");
    let name = file::name(program, set, limits);
    let path = directory.join(format!("{name}.snapshot"));

    // TRUST: the image is trusted under the rule the compiled cache is (the `SAFETY` comment on
    // `Module::deserialize_file` in `engine::compiled`): it was written only by this runner, by `file::write` below,
    // into a directory under the store that only the runner writes, and it is not hashed again when it is loaded.
    // `Snapshot::read` checks only that its header names this program and set and that the file has the length the
    // header states. The metadata in its pages passed the program's own digest check in the first step and is not
    // checked again, so a byte changed in the file between runs would reach the program unchecked; hashing the image
    // on every load would cost about what the snapshot saves.
    if let Ok(snapshot) = Snapshot::read(&path, program, set) {
        return Ok(snapshot);
    }

    fs::create_dir_all(&directory).map_err(Fault::runner)?;
    let lock = fs::File::create(directory.join(format!("{name}.lock"))).map_err(Fault::runner)?;
    lock.lock().map_err(Fault::runner)?;
    if let Ok(snapshot) = Snapshot::read(&path, program, set) {
        return Ok(snapshot);
    }

    let started = Instant::now();
    keeps_every_global(store, module, program)?;
    let made = make(store, engine, module, set, limits)?;
    let partial = directory.join(format!("{name}-{}.partial", process::id()));
    file::write(&partial, program, set, &made).map_err(Fault::runner)?;
    fs::rename(&partial, &path).map_err(Fault::runner)?;
    eprintln!(
        "wasm-rustc-run: made snapshot program={program} set={set} memory_bytes={} kept_pages={} millis={}",
        made.memory_bytes,
        made.pages.len(),
        started.elapsed().as_millis()
    );
    Snapshot::read(&path, program, set)
        .map_err(|error| Fault::runner(format!("reading the snapshot just written: {error}")))
}

/// Whether a state kept of `module`, the program `program` of `store`, holds every mutable global the module has:
/// each must be exported, since an instance's globals are read and set by their exported names.
///
/// # Errors
///
/// The runner's own [`Fault`] when the module has a mutable global it does not export.
pub fn keeps_every_global(store: &Store, module: &Module, program: Digest) -> Result<(), Fault> {
    let declared = globals::declared_mutable_globals(&store.path_of(program)).map_err(Fault::runner)?;
    let is_mutable_global = |export: &wasmtime::ExportType<'_>| {
        export.ty().global().is_some_and(|global| global.mutability() == Mutability::Var)
    };
    let exported = module.exports().filter(is_mutable_global).count();
    if declared != exported {
        return Err(Fault::runner(format!(
            "the module has {declared} mutable globals and exports {exported}: its state could not be kept whole"
        )));
    }
    Ok(())
}

/// The state a program's instance is in once the program has returned to the runner, before it is written or
/// given to another instance.
pub struct Made {
    pub memory_bytes: u64,
    pub fuel_burned: u64,
    pub globals: Vec<(String, Kept)>,
    /// Each page that differs from a fresh instance's memory, by index, with its bytes.
    pub pages: Vec<(u32, Vec<u8>)>,
}

/// Runs the first step on the set's world and takes the state it leaves.
fn make(store: &Store, engine: &Engine, module: &Module, set: Digest, limits: Limits) -> Result<Made, Fault> {
    let closure = store.closure(set).map_err(Fault::runner)?;
    let streams: Streams = (Box::new(io::empty()), Box::new(io::sink()), Box::new(io::stderr()));
    let (view, wasi) = View::build(store, set, &closure, streams)?;
    let (made, wasi) =
        engine::on_thread(engine, module, move |engine, module| first_step(engine, module, wasi, limits))?
            .join()
            .map_err(|_| Fault::runner("the runner panicked in a snapshot's first step"))??;
    let left = view.left(wasi.into_files());
    let wrote = left.result.is_some() || !left.staged.is_empty();
    if wrote {
        return Err(Fault::runner("the first step wrote under /out"));
    }
    Ok(made)
}

/// The program's first step, and the state it left compared with a fresh instance's.
pub fn first_step(engine: &Engine, module: &Module, wasi: Wasi, limits: Limits) -> Result<(Made, Wasi), Fault> {
    let (mut store, instance) = instantiate(engine, module, wasi, limits)?;
    let prepare = instance.get_typed_func::<(), i32>(&mut store, PREPARE).map_err(Fault::runner)?;
    let status = prepare.call(&mut store, ()).map_err(|error| Fault::runner(format!("{error:#}")))?;
    if status != 0 {
        return Err(Fault::runner(format!("the first step returned {status}")));
    }
    let made = take(engine, module, &mut store, &instance, limits)?;
    Ok((made, store.into_data().wasi))
}

/// The state of `instance` after its first step: its memory against a fresh instance's, its mutable globals and the
/// fuel burned.
pub fn take(
    engine: &Engine,
    module: &Module,
    store: &mut wasmtime::Store<State>,
    instance: &Instance,
    limits: Limits,
) -> Result<Made, Fault> {
    let fuel_burned = fuel_burned(store, limits)?;
    let globals = mutable_globals(module, store, instance)?;

    let world = Wasi::new(Files::new(), Box::new(io::empty()), Box::new(io::sink()), Box::new(io::sink()));
    let (mut fresh_store, fresh) = instantiate(engine, module, world, limits)?;
    let fresh_memory = memory(&mut fresh_store, &fresh)?;
    let fresh_bytes = fresh_memory.data(&fresh_store);
    let kept_memory = memory(store, instance)?;
    let bytes = kept_memory.data(&*store);

    let mut pages = Vec::new();
    for (index, page) in bytes.chunks(PAGE_BYTES).enumerate() {
        let start = index * PAGE_BYTES;
        let differs = fresh_bytes
            .get(start..start + page.len())
            .map_or_else(|| page.iter().any(|byte| *byte != 0), |fresh_page| fresh_page != page);
        if differs {
            let index = u32::try_from(index).map_err(Fault::runner)?;
            pages.push((index, page.to_vec()));
        }
    }
    Ok(Made { memory_bytes: bytes.len() as u64, fuel_burned, globals, pages })
}

/// The fuel the program of `store` has burned: none when the run has no bound of fuel.
fn fuel_burned(store: &wasmtime::Store<State>, limits: Limits) -> Result<u64, Fault> {
    match limits.fuel {
        Some(fuel) => Ok(fuel - store.get_fuel().map_err(Fault::runner)?),
        None => Ok(0),
    }
}

/// Every mutable global the module exports, with its value.
fn mutable_globals(
    module: &Module,
    store: &mut wasmtime::Store<State>,
    instance: &Instance,
) -> Result<Vec<(String, Kept)>, Fault> {
    let mut globals = Vec::new();
    for export in module.exports() {
        let Some(global) = export.ty().global().cloned() else {
            continue;
        };
        if global.mutability() != Mutability::Var {
            continue;
        }
        let value = instance
            .get_global(&mut *store, export.name())
            .ok_or_else(|| Fault::runner(format!("no global {}", export.name())))?
            .get(&mut *store);
        let kept = match value {
            Val::I32(value) => Kept::I32(value),
            Val::I64(value) => Kept::I64(value),
            _ => return Err(Fault::runner(format!("the global {} is not an integer", export.name()))),
        };
        globals.push((export.name().to_owned(), kept));
    }
    Ok(globals)
}

fn instantiate(
    engine: &Engine,
    module: &Module,
    wasi: Wasi,
    limits: Limits,
) -> Result<(wasmtime::Store<State>, Instance), Fault> {
    let mut store = wasmtime::Store::new(engine, State::new(wasi, limits.memory_limit_bytes));
    store.limiter(|state| state as &mut dyn wasmtime::ResourceLimiter);
    if let Some(fuel) = limits.fuel {
        store.set_fuel(fuel).map_err(Fault::runner)?;
    }
    let mut linker = Linker::new(engine);
    wasi::link(&mut linker).map_err(Fault::runner)?;
    let instance = linker.instantiate(&mut store, module).map_err(Fault::runner)?;
    Ok((store, instance))
}

fn memory(store: &mut wasmtime::Store<State>, instance: &Instance) -> Result<wasmtime::Memory, Fault> {
    instance.get_memory(&mut *store, "memory").ok_or_else(|| Fault::runner("the module exports no memory"))
}

/// How a run from a snapshot ended.
#[allow(clippy::large_enum_variant, reason = "one per run, moved once from the program's thread")]
pub enum Second {
    /// The program stopped as a fresh run stops.
    Stopped(Finished),
    /// The run reached a bound of fuel or memory, which the fresh run of the same crate may not reach: the first
    /// step read and checked every library of the set, and a fresh run reads only those the crate loads. The runner
    /// runs it again fresh, and the fresh run's outcome is the run's.
    Bound(Fault),
}

/// Runs the program's second step in `wasi`'s world from `snapshot`: as [`engine::run`] runs `_start`, and in
/// parts when `entry` says so.
pub fn run(
    engine: &Engine,
    module: &Module,
    snapshot: Snapshot,
    wasi: Wasi,
    limits: Limits,
    entry: Entry,
) -> Result<Second, Fault> {
    let guest = engine::on_thread(engine, module, move |engine, module| {
        second_step(engine, module, &snapshot, wasi, limits, &entry)
    })?;
    guest.join().map_err(|_| Fault::runner("the runner panicked while the program ran"))?
}

fn second_step(
    engine: &Engine,
    module: &Module,
    snapshot: &Snapshot,
    wasi: Wasi,
    limits: Limits,
    entry: &Entry,
) -> Result<Second, Fault> {
    let (mut store, instance) = instantiate(engine, module, wasi, limits)?;
    if let Err(fault) = snapshot.give(&mut store, &instance, limits, Restore::for_engine(engine)) {
        // The kept memory is itself past the memory's bound.
        if store.data().memory_refused {
            return Ok(Second::Bound(fault));
        }
        return Err(fault);
    }
    let (started, store) = match entry {
        Entry::Whole => (call_for_status(&mut store, &instance, MAIN), store),
        Entry::InParts(parts) => {
            let (ended, store, _) = parts::call(engine, module, limits, store, instance, parts)?;
            (ended, store)
        }
    };
    let State { mut wasi, memory_bytes, memory_refused, tasks, tasks_millis, took, said, .. } = store.into_data();
    match engine::stopped(started, &mut wasi) {
        Stop::Fault(fault) if bound(&fault, memory_refused) => Ok(Second::Bound(fault.of_a_program_at(memory_bytes))),
        stop => Ok(Second::Stopped(Finished { stop, wasi, memory_bytes, tasks, tasks_millis, took, said })),
    }
}

/// Whether `fault` is a bound of fuel or memory: the fuel ran out, the runner's memory bound was reached, or the
/// program trapped after a growth of its memory was refused (`memory_refused`), which is how a program meets the
/// memory type's maximum or a pooling allocator's slot. Any other fault, a trap without a refused growth included, is
/// the program's own and the run's outcome.
pub const fn bound(fault: &Fault, memory_refused: bool) -> bool {
    match fault.reason {
        FaultReason::OutOfFuel | FaultReason::OutOfMemory => true,
        FaultReason::Trapped => memory_refused,
        _ => false,
    }
}

/// Calls the entry `name`, which takes nothing and answers a status, as `_start` calls `main`: a status other than
/// 0 is the exit `_start` would make with it.
pub fn call_for_status(store: &mut wasmtime::Store<State>, instance: &Instance, name: &str) -> Result<(), Ended> {
    let entry = instance.get_typed_func::<(), i32>(&mut *store, name).map_err(Ended::NeverRan)?;
    match entry.call(&mut *store, ()) {
        Ok(0) => Ok(()),
        Ok(status) => Err(Ended::Stopped(wasmtime::Error::new(wasi::Exit(status.cast_unsigned())))),
        Err(error) => Err(Ended::Stopped(error)),
    }
}
