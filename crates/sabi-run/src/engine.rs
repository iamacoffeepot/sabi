//! The engine: Wasmtime, embedded. A program is compiled once per digest and set of settings into a cache beside
//! the store, and run on a thread of its own with the stack a compiler needs.

use crate::compiled_file;
#[cfg(target_os = "linux")]
use crate::hugepages;
#[cfg(target_os = "linux")]
use crate::memory_file::{FileMemories, Lends, Lent};
use crate::parts::{self, Entry};
use crate::task::Dependency;
use crate::wasi::{self, Exit, Wasi};
use crate::{Fault, FaultReason};
use sabi_contracts::TAG_BYTES;
use sabi_digest::Digest;
use sabi_store::Store;
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Instant;
use wasmtime::{Config, Engine, Linker, Module, ResourceLimiter, Trap};

/// The most native stack a program's calls may use. rustc recurses deeply; upstream gives its own thread 17 MiB of
/// native stack, and wasm frames are larger.
const MAX_WASM_STACK_BYTES: usize = 64 << 20;

/// Native stack kept for the runner's own frames under and above the program's.
const HOST_STACK_MARGIN_BYTES: usize = 16 << 20;

/// The native stack of a thread a program runs on.
pub const PROGRAM_STACK_BYTES: usize = MAX_WASM_STACK_BYTES + HOST_STACK_MARGIN_BYTES;

/// Named in every cached compilation. Raise it when a setting below changes what compiled code is valid.
pub const SETTINGS_REVISION: u32 = 1;

/// The Wasmtime release the runner embeds, read from this crate's manifest, which pins it: the version is written
/// in one place.
fn wasmtime_version() -> Option<&'static str> {
    let pinned = include_str!("../Cargo.toml").lines().find(|line| line.starts_with("wasmtime = "))?;
    pinned.split_once("version = \"=")?.1.split('"').next()
}

/// A switch the runner turns on in the engine. The table is what `engine` applies and what `settings` prints, so
/// that the two cannot disagree.
struct Switch {
    /// The `wasmtime::Config` method.
    method: &'static str,
    /// The word the Wasmtime command takes for the same switch after `-W`.
    command_word: &'static str,
    turn_on: fn(&mut Config),
}

const SWITCHES: [Switch; 4] = [
    Switch {
        method: "cranelift_nan_canonicalization",
        command_word: "nan-canonicalization",
        turn_on: |config| {
            config.cranelift_nan_canonicalization(true);
        },
    },
    // Relaxed SIMD is on by Wasmtime's default already; it is named here so that a module using it is accepted by
    // choice and the command is told so too. Its instructions give the proposal's deterministic results, below.
    Switch {
        method: "wasm_relaxed_simd",
        command_word: "relaxed-simd",
        turn_on: |config| {
            config.wasm_relaxed_simd(true);
        },
    },
    Switch {
        method: "relaxed_simd_deterministic",
        command_word: "relaxed-simd-deterministic",
        turn_on: |config| {
            config.relaxed_simd_deterministic(true);
        },
    },
    Switch {
        method: "wasm_exceptions",
        command_word: "exceptions",
        turn_on: |config| {
            config.wasm_exceptions(true);
        },
    },
];

/// What the Wasmtime command has on and this build of the engine does not have at all: the crate is built without
/// its `threads` and `component-model` features. Each is the word the command takes after `-W` to switch it off.
const ABSENT_COMMAND_WORDS: [&str; 3] = ["threads", "shared-memory", "component-model"];

/// A module whose one function reads memory with an atomic instruction of the threads proposal:
/// `(module (memory 1) (func (result i32) i32.const 0 i32.atomic.load))`.
const ATOMIC_LOAD_MODULE: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // the header
    0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f, // one type: no parameter, one i32 result
    0x03, 0x02, 0x01, 0x00, // one function of that type
    0x05, 0x03, 0x01, 0x00, 0x01, // one memory of one page, not shared
    0x0a, 0x0a, 0x01, 0x08, 0x00, 0x41, 0x00, 0xfe, 0x10, 0x02, 0x00, 0x0b, // i32.const 0, i32.atomic.load, end
];

/// The bounds a run is held to.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub fuel: Option<u64>,
    pub memory_limit_bytes: Option<u64>,
}

/// How the engine stopped.
pub enum Stop {
    /// The program returned from `_start` or exited with status 0.
    Exited,
    /// It did not.
    Fault(Fault),
}

/// The engine, with the settings that make a result independent of the host processor, fuel when a bound is given,
/// and the WASM exceptions proposal that programs built to unwind are compiled against.
pub fn engine(limits: Limits) -> Result<Engine, Fault> {
    built(&config(limits))
}

/// Which allocation strategy a cached engine uses.
///
/// `Pooled` and `OnDemand` share identical compiled code (`<program>-plain-rN.cwasm`). `Kept` disables copy-on-write memory
/// initialization for `memfd`-backed memories, so Wasmtime refuses code compiled for the other engines and `Kept`
/// caches its own compiled form (`<program>-plain-kept-rN.cwasm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EngineKind {
    /// Pooled instances with resident linear memory: for fresh non-snapshot runs (`emit`, `link`, whole `analyse`).
    Pooled,
    /// On-demand linear memory: for runs that map library-set snapshots (`SABI_SNAPSHOT_SETS`).
    OnDemand,
    /// On-demand `memfd` linear memory: for paused runs whose state is kept and forked into tasks.
    Kept,
}

impl EngineKind {
    /// What the name of a program's compiled form carries for this engine, after whether it counts fuel.
    const fn in_a_file_name(self) -> &'static str {
        match self {
            Self::Pooled | Self::OnDemand => "",
            Self::Kept => "-kept",
        }
    }
}

/// The engine for fresh non-snapshot runs: as [`engine`], using Wasmtime's pooling allocator (when built with the
/// `pooling` feature) so linear memory stays resident across repeated runs in the same process.
pub fn engine_pooled(limits: Limits) -> Result<Engine, Fault> {
    #[cfg(feature = "pooling")]
    {
        let mut config = config(limits);
        let slots = u32::try_from(
            thread::available_parallelism().map_or(16, |count| count.get().saturating_mul(2)).clamp(16, 64),
        )
        .unwrap_or(64);
        let mut pool = wasmtime::PoolingAllocationConfig::new();
        pool.total_core_instances(slots)
            .total_memories(slots)
            .total_tables(slots)
            .total_gc_heaps(slots)
            .max_core_instance_size(4 << 20)
            .max_memories_per_module(2)
            .max_tables_per_module(4)
            .table_elements(1 << 20)
            .max_memory_size(4 << 30)
            .linear_memory_keep_resident(256 << 20)
            .table_keep_resident(8 << 20);
        config.allocation_strategy(wasmtime::InstanceAllocationStrategy::Pooling(pool));
        built(&config)
    }
    #[cfg(not(feature = "pooling"))]
    {
        engine(limits)
    }
}

/// The engine for a run whose paused program is kept: as [`engine`], with each instance's memory a file the kernel
/// holds where the platform has one, so that keeping the program copies none of its memory
/// ([`crate::memory_file`]). The engine refuses code compiled for the other engines, so it caches its own compiled
/// form ([`EngineKind::Kept`]).
pub fn engine_for_kept(limits: Limits) -> Result<Engine, Fault> {
    #[cfg_attr(not(target_os = "linux"), expect(unused_mut, reason = "only a platform with such a file sets it"))]
    let mut config = config(limits);
    // The engine keeps a module's data as an image of its own and lays it over a memory it made itself. It has no
    // way to lay one over a memory made for it, and takes for granted that it is never asked to: the data is
    // copied in instead.
    #[cfg(target_os = "linux")]
    config.with_host_memory(Arc::new(FileMemories)).memory_init_cow(false);
    built(&config)
}

type EngineCacheKey = (EngineKind, bool);
type ModuleCacheKey = (PathBuf, Digest, EngineKind, bool);
type EngineSlot = Arc<Mutex<Option<Engine>>>;
type ModuleSlot = Arc<Mutex<Option<Module>>>;

static ENGINE_CACHE: OnceLock<Mutex<BTreeMap<EngineCacheKey, EngineSlot>>> = OnceLock::new();
static MODULE_CACHE: OnceLock<Mutex<BTreeMap<ModuleCacheKey, ModuleSlot>>> = OnceLock::new();

fn engine_cache() -> &'static Mutex<BTreeMap<EngineCacheKey, EngineSlot>> {
    ENGINE_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn module_cache() -> &'static Mutex<BTreeMap<ModuleCacheKey, ModuleSlot>> {
    MODULE_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Returns a process-wide cached [`Engine`] for `(kind, limits.fuel.is_some())`, building it once per key even when
/// multiple worker threads start concurrently.
pub fn cached_engine(kind: EngineKind, limits: Limits) -> Result<Engine, Fault> {
    let key = (kind, limits.fuel.is_some());
    let slot = engine_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(None)))
        .clone();
    let mut entry = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(found) = entry.as_ref() {
        return Ok(found.clone());
    }
    let created = match kind {
        EngineKind::Pooled => engine_pooled(limits)?,
        EngineKind::OnDemand => engine(limits)?,
        EngineKind::Kept => engine_for_kept(limits)?,
    };
    *entry = Some(created.clone());
    drop(entry);
    Ok(created)
}

/// Returns a process-wide cached [`Module`] for `(store, program, kind, limits.fuel.is_some())`, falling back to
/// [`compiled`] once per key so concurrent workers share a single deserialization and hugepage collapse.
pub fn cached_compiled(
    store: &Store,
    kind: EngineKind,
    engine: &Engine,
    program: Digest,
    framed: impl FnOnce() -> Result<Vec<u8>, Fault>,
    limits: Limits,
) -> Result<(Module, Load), Fault> {
    let key = (store.root().to_path_buf(), program, kind, limits.fuel.is_some());
    let slot = module_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(None)))
        .clone();
    let mut entry = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(found) = entry.as_ref() {
        return Ok((found.clone(), Load { compiled: false, millis: 0 }));
    }
    let (module, load) = compiled(store, engine, kind, program, framed, limits)?;
    *entry = Some(module.clone());
    drop(entry);
    Ok((module, load))
}

fn built(config: &Config) -> Result<Engine, Fault> {
    Engine::new(config).map_err(|error| Fault::runner(format!("building the engine: {error:#}")))
}

/// The settings of every engine the runner builds.
fn config(limits: Limits) -> Config {
    let mut config = Config::new();
    for switch in &SWITCHES {
        (switch.turn_on)(&mut config);
    }
    config.consume_fuel(limits.fuel.is_some());
    config.max_wasm_stack(MAX_WASM_STACK_BYTES);

    // The runner uses no async stacks, but the engine refuses a wasm stack larger than this setting all the same.
    config.async_stack_size(MAX_WASM_STACK_BYTES + HOST_STACK_MARGIN_BYTES);
    config
}

/// The engine's settings as lines for a proof to read (`sabi-run settings`): what is on, the sizes, and whether this
/// engine takes a module of the threads proposal, which is asked of the engine itself and not restated.
pub fn settings() -> Result<Vec<String>, Fault> {
    let engine = engine(Limits { fuel: None, memory_limit_bytes: None })?;
    let threads = if Module::validate(&engine, ATOMIC_LOAD_MODULE).is_ok() {
        "accepted"
    } else {
        "refused"
    };

    let version = wasmtime_version()
        .ok_or_else(|| Fault::runner("the manifest this runner was built from pins no Wasmtime release"))?;
    let mut lines = vec![format!("engine name=wasmtime version={version} settings_revision={SETTINGS_REVISION}")];
    lines.extend(SWITCHES.iter().map(|switch| format!("on setting={}", switch.method)));
    lines.push(format!("size setting=max_wasm_stack bytes={MAX_WASM_STACK_BYTES}"));
    lines.push(format!("size setting=async_stack_size bytes={}", MAX_WASM_STACK_BYTES + HOST_STACK_MARGIN_BYTES));
    lines.push("chosen setting=consume_fuel by=--fuel".to_string());
    lines.push(format!("{threads} proposal=threads"));
    lines.push("refused proposal=component-model".to_string());
    Ok(lines)
}

/// The words that make the Wasmtime command of the same release run a module under this engine's settings, one to a
/// line (`sabi-run settings --command-flags`): what the command has on and this engine lacks is switched off, each
/// switch of the runner is switched on, and the stack is the runner's. Fuel is the caller's, as it is here.
#[must_use]
pub fn command_flags() -> Vec<String> {
    let absent = ABSENT_COMMAND_WORDS.iter().map(|word| format!("{word}=n"));
    let on = SWITCHES.iter().map(|switch| format!("{}=y", switch.command_word));
    let stack = [
        format!("max-wasm-stack={MAX_WASM_STACK_BYTES}"),
        format!("async-stack-size={}", MAX_WASM_STACK_BYTES + HOST_STACK_MARGIN_BYTES),
    ];
    absent.chain(on).chain(stack).flat_map(|word| ["-W".to_string(), word]).collect()
}

/// How a program's compiled form was come by, for the experiment's timings.
#[derive(Debug, Clone, Copy)]
pub struct Load {
    /// Whether the engine compiled the module in this call; false when the cache held it.
    pub compiled: bool,
    /// How long the load took: compiling and writing the cache when `compiled`, else opening the cached file.
    pub millis: u64,
}

/// The compiled form of the program for `engine` (of `kind`), made now if the cache does not hold it. `framed`
/// fetches the module's framed bytes from the store, and is called only when the engine has to compile.
pub fn compiled(
    store: &Store,
    engine: &Engine,
    kind: EngineKind,
    program: Digest,
    framed: impl FnOnce() -> Result<Vec<u8>, Fault>,
    limits: Limits,
) -> Result<(Module, Load), Fault> {
    let started = Instant::now();
    let load =
        |compiled: bool| Load { compiled, millis: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX) };
    let fuelled = if limits.fuel.is_some() {
        "fuel"
    } else {
        "plain"
    };
    let cache = store.root().join(".compiled");
    let name = format!("{program}-{fuelled}{}-r{SETTINGS_REVISION}", kind.in_a_file_name());
    let path = cache.join(format!("{name}.cwasm"));

    if let Some(module) = cached_on_disk(engine, &path) {
        return Ok((module, load(false)));
    }

    // One process compiles and the others wait for its file. Compiling the analyse module takes minutes of processor
    // time and over 5 GB of memory, and a test suite starts many runners at once on a store that has no compiled
    // form yet: without the lock each of them would compile it. The lock is released when `lock` is dropped.
    fs::create_dir_all(&cache).map_err(Fault::runner)?;
    let lock = fs::File::create(cache.join(format!("{name}.lock"))).map_err(Fault::runner)?;
    lock.lock().map_err(Fault::runner)?;

    // Another process may have compiled the program while this one waited for the lock; the time waited is then this
    // load's `millis`, and `compiled` is false because this process compiled nothing.
    if let Some(module) = cached_on_disk(engine, &path) {
        return Ok((module, load(false)));
    }

    let framed = framed()?;
    let wasm = &framed[TAG_BYTES.min(framed.len())..];
    let serialized = engine
        .precompile_module(wasm)
        .map_err(|error| Fault::new(FaultReason::ProgramInvalid, format!("{error:#}")))?;

    compiled_file::write(&path, &serialized).map_err(Fault::runner)?;

    // SAFETY: these are the bytes `precompile_module` just returned.
    let module = unsafe { deserialize_cached_module(engine, &path) }
        .map_err(|error| Fault::runner(format!("loading the compiled program: {error:#}")))?;
    Ok((module, load(true)))
}

/// The compiled form at `path`: none when there is none, when its bytes are not the ones the runner wrote, or when
/// Wasmtime refuses it as made by another version or with other settings. The caller then compiles again.
fn cached_on_disk(engine: &Engine, path: &Path) -> Option<Module> {
    if !compiled_file::is_whole(path) {
        return None;
    }
    // SAFETY: the file holds what `compiled` wrote there, which `precompile_module` returned to this runner or an
    // earlier run of it.
    unsafe { deserialize_cached_module(engine, path) }.ok()
}

/// Deserializes a trusted `.cwasm` from `path`, promoting large `.text` mappings to 2 MiB hugepages on Linux.
///
/// # Safety
///
/// Same as [`Module::deserialize_file`]: `path` must hold bytes produced by [`Engine::precompile_module`].
unsafe fn deserialize_cached_module(engine: &Engine, path: &Path) -> wasmtime::Result<Module> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: Caller guarantees `path` holds a trusted precompiled module.
        unsafe { hugepages::deserialize_module(engine, path) }
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: Caller guarantees `path` holds a trusted precompiled module.
        unsafe { Module::deserialize_file(engine, path) }
    }
}

/// Removes the program's cached compilations (on disk and in process), so that the next load compiles: for timing
/// the uncached load.
pub fn forget_compiled(store: &Store, program: Digest) -> Result<(), Fault> {
    {
        let mut cache = module_cache().lock().unwrap_or_else(PoisonError::into_inner);
        cache.retain(|(root, digest, _, _), _| !(root == store.root() && *digest == program));
    }
    let every_form = [
        ("fuel", EngineKind::OnDemand),
        ("fuel", EngineKind::Kept),
        ("plain", EngineKind::OnDemand),
        ("plain", EngineKind::Kept),
    ];
    for (fuelled, kind) in every_form {
        let name = format!("{program}-{fuelled}{}-r{SETTINGS_REVISION}.cwasm", kind.in_a_file_name());
        let path = store.root().join(".compiled").join(name);
        compiled_file::remove(&path).map_err(|error| Fault::runner(format!("{}: {error}", path.display())))?;
    }
    Ok(())
}

/// A memory bound was reached: how a run ends with `OutOfMemory`.
#[derive(Debug)]
struct MemoryBoundReached {
    wanted_bytes: usize,
    limit_bytes: u64,
}

impl fmt::Display for MemoryBoundReached {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "the program asked for {} bytes of memory and its bound is {}", self.wanted_bytes, self.limit_bytes)
    }
}

impl Error for MemoryBoundReached {}

/// What a program's store holds: its world, the bound on its memory, and the macro sessions it has started.
pub struct State {
    pub wasi: Wasi,
    memory_limit_bytes: Option<u64>,
    /// The largest size the engine let the program's memory reach. A WASM memory never shrinks, so this is its size
    /// when the program stopped, and the run's peak.
    pub memory_bytes: u64,
    /// Whether a growth of the program's memory was refused: past the runner's bound, past the memory type's
    /// maximum, past what the engine's allocator holds for a memory (a pooling allocator's slot), or by the host.
    pub memory_refused: bool,
    /// What each task left that the runner gave this program while it was paused, in the order they were run.
    pub tasks: Vec<TaskRun>,
    /// How long the run waited at its pauses for its tasks, in all.
    pub tasks_millis: u64,
    /// Whether the runner gave the program anything its tasks worked out.
    pub took: Took,
    /// What the program said of its result when its run in parts ended.
    pub said: Said,
    /// Whether a kept program, or an instance given one, has this program's memory file as its image. The program
    /// is not called while one has.
    #[cfg(target_os = "linux")]
    pub lends: Lends,
    /// The memory files of other programs that this program's memory is mapped from.
    #[cfg(target_os = "linux")]
    pub images: Vec<Lent>,
}

/// Whether a run's program was given anything its tasks worked out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Took {
    /// Nothing: what the program did is all its own work.
    Nothing,
    /// Something a task wrote, which the program took in place of working it out.
    FromTasks,
}

/// What the program of a run in parts said of its result when the run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    /// Nothing: the result stands as any run's does.
    Nothing,
    /// That it is not the result a whole run gives: it is thrown away, and the crate is run whole.
    NotAsWhole,
}

/// A task as it ended: a paused program was kept, and an instance given what was kept did the task and stopped.
pub struct TaskRun {
    /// The pause the program was kept at.
    pub pause: i32,
    /// The task, as the framed bytes of its artifact.
    pub task: Arc<[u8]>,
    /// How the task's instance stopped.
    pub stop: Stop,
    /// The task's world as it left it, its answer under `/out` as a run's result is.
    pub wasi: Wasi,
    /// What the task's answer depended on beside the input of the run it was forked from.
    pub dependencies: Vec<Dependency>,
}

impl State {
    pub fn new(wasi: Wasi, memory_limit_bytes: Option<u64>) -> Self {
        Self {
            wasi,
            memory_limit_bytes,
            memory_bytes: 0,
            memory_refused: false,
            tasks: Vec::new(),
            tasks_millis: 0,
            took: Took::Nothing,
            said: Said::Nothing,
            #[cfg(target_os = "linux")]
            lends: Lends::default(),
            #[cfg(target_os = "linux")]
            images: Vec::new(),
        }
    }

    /// Takes on what the instance this program ran in before had come to: a growth of its memory refused there is
    /// one refused to the program, and the tasks run from it, and what the program took from them, are the run's.
    pub fn carry_on_from(&mut self, memory_refused: bool, tasks: Vec<TaskRun>, tasks_millis: u64, took: Took) {
        self.memory_refused = self.memory_refused || memory_refused;
        self.tasks = tasks;
        self.tasks_millis = tasks_millis;
        self.took = took;
    }
}

/// A program's run as it ended.
pub struct Finished {
    /// How the engine stopped.
    pub stop: Stop,
    /// The world as the program left it.
    pub wasi: Wasi,
    /// The size in bytes the program's memory had reached.
    pub memory_bytes: u64,
    /// What each task left that the program was given while paused.
    pub tasks: Vec<TaskRun>,
    /// How long the run waited at its pauses for its tasks, in all.
    pub tasks_millis: u64,
    /// Whether the program was given anything its tasks worked out.
    pub took: Took,
    /// What the program said of its result when its run in parts ended.
    pub said: Said,
}

impl AsMut<Wasi> for State {
    fn as_mut(&mut self) -> &mut Wasi {
        &mut self.wasi
    }
}

impl ResourceLimiter for State {
    fn memory_growing(&mut self, _current: usize, desired: usize, maximum: Option<usize>) -> wasmtime::Result<bool> {
        match self.memory_limit_bytes {
            Some(limit_bytes) if desired as u64 > limit_bytes => {
                self.memory_refused = true;
                Err(wasmtime::Error::new(MemoryBoundReached { wanted_bytes: desired, limit_bytes }))
            }
            _ => {
                // The engine asks even for a size past the memory's own maximum, and then refuses it itself.
                let within_maximum = maximum.is_none_or(|maximum| desired <= maximum);
                if within_maximum {
                    self.memory_bytes = self.memory_bytes.max(desired as u64);
                }
                Ok(true)
            }
        }
    }

    /// The engine refused a growth this limiter let through: past the memory type's maximum or the allocator's
    /// room, or the host had no memory to give. The program sees `memory.grow` fail and goes on as it chooses.
    fn memory_grow_failed(&mut self, _error: wasmtime::Error) -> wasmtime::Result<()> {
        self.memory_refused = true;
        Ok(())
    }

    fn table_growing(&mut self, _current: usize, _desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        Ok(true)
    }
}

/// Runs the program in `wasi`'s world, with nothing else in reach.
pub fn run(engine: &Engine, module: &Module, wasi: Wasi, limits: Limits, entry: Entry) -> Result<Finished, Fault> {
    let guest = on_thread(engine, module, move |engine, module| instance(engine, module, wasi, limits, &entry))?;
    guest.join().map_err(|_| Fault::runner("the runner panicked while the program ran"))?
}

/// A thread with the stack a program needs, running `body`.
pub fn on_thread<T: Send + 'static>(
    engine: &Engine,
    module: &Module,
    body: impl FnOnce(&Engine, &Module) -> T + Send + 'static,
) -> Result<JoinHandle<T>, Fault> {
    let (engine, module) = (engine.clone(), module.clone());
    let thread = thread::Builder::new()
        .name("program".to_string())
        .stack_size(PROGRAM_STACK_BYTES)
        .spawn(move || body(&engine, &module));
    thread.map_err(|error| Fault::runner(format!("starting the program's thread: {error}")))
}

/// The program from instantiation to its stop: in one instance, or in one to each part of a run in parts that asks
/// for them.
fn instance(engine: &Engine, module: &Module, wasi: Wasi, limits: Limits, entry: &Entry) -> Result<Finished, Fault> {
    let mut store = wasmtime::Store::new(engine, State::new(wasi, limits.memory_limit_bytes));
    store.limiter(|state| state as &mut dyn ResourceLimiter);

    let (started, store) = start(engine, module, store, limits, entry)?;
    let State { mut wasi, memory_bytes, tasks, tasks_millis, took, said, .. } = store.into_data();
    let stop = stopped(started, &mut wasi);
    Ok(Finished { stop, wasi, memory_bytes, tasks, tasks_millis, took, said })
}

/// How an entry's call ended, as the run's stop.
pub fn stopped(started: Result<(), Ended>, wasi: &mut Wasi) -> Stop {
    match started {
        Ok(()) => Stop::Exited,
        Err(Ended::NeverRan(error)) => {
            Stop::Fault(Fault::new(reason(&error, FaultReason::ProgramInvalid), detail(&error)))
        }
        Err(Ended::Stopped(error)) => match error.downcast_ref::<Exit>() {
            Some(Exit(0)) => Stop::Exited,
            Some(exit) => Stop::Fault(Fault::new(FaultReason::Failed, exit.to_string())),
            None => {
                // The whole of what the engine says, frames included, goes to the run's standard error for whoever
                // debugs the program; the fault's detail keeps the lines that say what happened.
                wasi.note(&format!("\nsabi-run: {error:?}\n"));
                Stop::Fault(Fault::new(reason(&error, FaultReason::Trapped), detail(&error)))
            }
        },
    }
}

/// Why `start` did not return normally.
pub enum Ended {
    /// The module did not instantiate or lacks the entry the run is driven by.
    NeverRan(wasmtime::Error),
    /// The entry ran and stopped by an exit, a trap or a bound.
    Stopped(wasmtime::Error),
}

/// Instantiates the module in `store` and runs it as `entry` says: how the run ended, and the store it ended in,
/// which is `store` unless the run's parts each had an instance.
fn start(
    engine: &Engine,
    module: &Module,
    mut store: wasmtime::Store<State>,
    limits: Limits,
    entry: &Entry,
) -> Result<(Result<(), Ended>, wasmtime::Store<State>), Fault> {
    let instance = match instantiated(engine, module, &mut store, limits) {
        Ok(instance) => instance,
        Err(error) => return Ok((Err(Ended::NeverRan(error)), store)),
    };
    match entry {
        Entry::Whole => {
            let ended = whole(&mut store, &instance);
            Ok((ended, store))
        }
        Entry::InParts(parts) => {
            let (ended, store, _) = parts::call(engine, module, limits, store, instance, parts)?;
            Ok((ended, store))
        }
    }
}

/// An instance of the module in `store`, with the run's fuel and preview 1.
fn instantiated(
    engine: &Engine,
    module: &Module,
    store: &mut wasmtime::Store<State>,
    limits: Limits,
) -> wasmtime::Result<wasmtime::Instance> {
    if let Some(fuel) = limits.fuel {
        store.set_fuel(fuel)?;
    }

    let mut linker = Linker::new(engine);
    wasi::link(&mut linker)?;
    linker.instantiate(&mut *store, module)
}

/// Runs the program from its start to its end.
fn whole(store: &mut wasmtime::Store<State>, instance: &wasmtime::Instance) -> Result<(), Ended> {
    let start = instance.get_typed_func::<(), ()>(&mut *store, "_start").map_err(Ended::NeverRan)?;
    start.call(&mut *store, ()).map_err(Ended::Stopped)
}

/// The fault an engine error is: a bound the runner set, or `otherwise`.
fn reason(error: &wasmtime::Error, otherwise: FaultReason) -> FaultReason {
    let out_of_fuel = matches!(error.downcast_ref::<Trap>(), Some(Trap::OutOfFuel));
    let out_of_memory = error.is::<MemoryBoundReached>();
    if out_of_fuel {
        FaultReason::OutOfFuel
    } else if out_of_memory {
        FaultReason::OutOfMemory
    } else {
        otherwise
    }
}

/// What the engine said, on one line, without its backtrace of frame addresses.
fn detail(error: &wasmtime::Error) -> String {
    let said = format!("{error:?}");
    let is_frame =
        |line: &&str| line.trim_start().split(':').nth(1).is_some_and(|rest| rest.trim_start().starts_with("0x"));
    let lines: Vec<&str> = said.lines().map(str::trim).filter(|line| !is_frame(line) && !line.is_empty()).collect();
    let from = lines.len().saturating_sub(8);
    lines[from..].join(" | ")
}

#[cfg(test)]
mod tests {
    use super::{ABSENT_COMMAND_WORDS, Limits, command_flags, engine, settings, wasmtime_version};
    use std::{env, fs, process};

    #[test]
    fn the_settings_printed_are_the_ones_the_engine_was_built_and_configured_with() {
        // The bug this catches: a proof matches the Wasmtime command to settings the runner printed, and the runner
        // printed a release or a feature set it is not built with. Tripwire: the release is read from this crate's
        // own manifest, and the features the flags call absent are absent there.
        let manifest = include_str!("../Cargo.toml");
        let pinned =
            manifest.lines().find(|line| line.starts_with("wasmtime = ")).expect("the manifest names wasmtime");
        let version = wasmtime_version().expect("the manifest pins one release");
        assert!(
            version.split('.').count() == 3 && version.chars().all(|digit| digit.is_ascii_digit() || digit == '.'),
            "{version}"
        );
        assert!(pinned.contains("default-features = false"), "{pinned}");
        assert!(!pinned.contains("\"threads\"") && !pinned.contains("\"component-model\""), "{pinned}");

        // Asked of the engine, not restated: a module with one atomic instruction is refused whole.
        let lines = settings().expect("the engine builds");
        assert!(lines[0].starts_with(&format!("engine name=wasmtime version={version} ")), "{lines:?}");
        assert!(lines.contains(&"refused proposal=threads".to_string()), "{lines:?}");
        assert!(lines.contains(&"on setting=wasm_exceptions".to_string()), "{lines:?}");

        let flags = command_flags();
        for word in ABSENT_COMMAND_WORDS {
            assert!(flags.contains(&format!("{word}=n")), "{flags:?}");
        }
        assert!(flags.contains(&"exceptions=y".to_string()), "{flags:?}");
        assert_eq!(flags.iter().filter(|word| *word == "-W").count() * 2, flags.len());
    }

    #[test]
    fn a_relaxed_simd_instruction_gives_the_deterministic_result_on_any_host() {
        // The bug this catches: the engine left to the host's fastest lowering of relaxed SIMD, so that a program
        // compiled with it gives other bytes on another processor. `i32x4.relaxed_dot_i8x16_i7x16_add_s` of
        // sixteen lanes of -128 by sixteen lanes of -128 plus zero is four products of 16384 a lane, 65536, in the
        // deterministic profile; x86's `pmaddubsw` lowering gives -65536, and a 16-bit intermediate sum gives
        // -65536 too.
        let operand = |byte: u8| [[0xfd, 0x0c].as_slice(), &[byte; 16]].concat();
        let body = [
            [0x00].as_slice(),
            &operand(0x80),
            &operand(0x80),
            &operand(0x00),
            &[0xfd, 0x93, 0x02, 0x0b], // i32x4.relaxed_dot_i8x16_i7x16_add_s, end
        ]
        .concat();
        let body_bytes = u8::try_from(body.len()).expect("the body is a few dozen bytes");
        let module_bytes = [
            [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00].as_slice(), // the header
            &[0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7b],                 // one type: no parameter, one v128 result
            &[0x03, 0x02, 0x01, 0x00],                                   // one function of that type
            &[0x07, 0x07, 0x01, 0x03, b'd', b'o', b't', 0x00, 0x00],     // exported as `dot`
            &[0x0a, body_bytes + 2, 0x01, body_bytes],                   // one body of that length
            &body,
        ]
        .concat();

        let engine = engine(Limits { fuel: None, memory_limit_bytes: None }).expect("the engine builds");
        let module = wasmtime::Module::new(&engine, &module_bytes).expect("a relaxed-simd module is accepted");
        let mut store = wasmtime::Store::new(&engine, ());
        let instance = wasmtime::Instance::new(&mut store, &module, &[]).expect("it instantiates");
        let dot = instance.get_typed_func::<(), wasmtime::V128>(&mut store, "dot").expect("it exports `dot`");
        let lanes = dot.call(&mut store, ()).expect("it runs").as_u128().to_le_bytes();

        // Tripwire: 65536 in each of the four 32-bit lanes, computed from the profile's definition above.
        assert_eq!(lanes, [0, 0, 1, 0].repeat(4).as_slice(), "{lanes:02x?}");
    }

    #[test]
    fn pooled_engine_shares_compiled_modules_with_on_demand_engine() {
        // Catches: pooling configuration changing compilation tunables so a `.cwasm` cached by an on-demand engine
        // fails to deserialize in a pooled engine, or vice versa.
        let minimal_wasm: &[u8] = &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let limits = Limits { fuel: None, memory_limit_bytes: None };
        let pooled = super::engine_pooled(limits).expect("pooled engine builds");
        let on_demand = engine(limits).expect("on-demand engine builds");

        let from_pooled = pooled.precompile_module(minimal_wasm).expect("precompiles under pooled engine");
        let from_on_demand = on_demand.precompile_module(minimal_wasm).expect("precompiles under on-demand engine");
        // SAFETY: both buffers were just returned by `precompile_module` above.
        unsafe {
            wasmtime::Module::deserialize(&on_demand, &from_pooled).expect("on-demand loads pooled .cwasm");
            wasmtime::Module::deserialize(&pooled, &from_on_demand).expect("pooled loads on-demand .cwasm");
        }
    }

    #[test]
    fn a_damaged_compiled_form_is_compiled_again_and_a_copied_one_is_not() {
        // The bugs this catches: a compiled form whose bytes were lost on disk handed to Wasmtime, which runs it and
        // crashes the runner; and one that only moved, with its store, compiled again, which for the analyse module
        // takes minutes.
        let minimal_wasm: &[u8] = &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let framed = [vec![0u8; super::TAG_BYTES], minimal_wasm.to_vec()].concat();
        let digest = sabi_digest::Digest::of(b"a damaged compiled form");
        let dir = env::temp_dir().join(format!("sabi-run-damaged-test-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = sabi_store::Store::at(&dir);
        let limits = Limits { fuel: None, memory_limit_bytes: None };
        let engine = engine(limits).expect("the engine builds");
        let compiles = || {
            let kind = super::EngineKind::OnDemand;
            let (_, load) = super::compiled(&store, &engine, kind, digest, || Ok(framed.clone()), limits)
                .expect("the program loads");
            load.compiled
        };
        assert!(compiles());
        assert!(!compiles());

        let file = fs::read_dir(dir.join(".compiled"))
            .expect("the cache")
            .map(|entry| entry.expect("an entry").path())
            .find(|path| path.extension().is_some_and(|extension| extension == "cwasm"))
            .expect("the compiled form");
        let whole = fs::read(&file).expect("the compiled form");

        fs::write(&file, vec![0; whole.len()]).expect("damage");
        assert!(compiles(), "the zeroed file is not used");

        fs::remove_file(&file).expect("remove");
        fs::write(&file, &whole).expect("copy");
        assert!(!compiles(), "the same bytes in another file are used");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_compiled_reuses_in_process_module_and_forget_evicts_it() {
        let minimal_wasm: &[u8] = &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let mut framed = vec![0u8; super::TAG_BYTES];
        framed.extend_from_slice(minimal_wasm);
        let digest = sabi_digest::Digest::of(&framed);

        let dir = env::temp_dir().join(format!("sabi-run-cache-test-{}-{}", process::id(), &digest.to_string()[..12]));
        let _ = fs::remove_dir_all(&dir);
        let store = sabi_store::Store::at(&dir);
        let limits = Limits { fuel: None, memory_limit_bytes: None };
        let engine = super::cached_engine(super::EngineKind::Pooled, limits).expect("cached engine");

        let (_, first) =
            super::cached_compiled(&store, super::EngineKind::Pooled, &engine, digest, || Ok(framed.clone()), limits)
                .expect("first compile");
        assert!(first.compiled);

        let (_, second) = super::cached_compiled(
            &store,
            super::EngineKind::Pooled,
            &engine,
            digest,
            || panic!("second call must hit the in-process module cache"),
            limits,
        )
        .expect("cache hit");
        assert!(!second.compiled);

        super::forget_compiled(&store, digest).expect("forget clears disk and memory cache");
        let (_, third) =
            super::cached_compiled(&store, super::EngineKind::Pooled, &engine, digest, || Ok(framed.clone()), limits)
                .expect("recompiles after forget");
        assert!(third.compiled);

        let _ = fs::remove_dir_all(&dir);
    }
}
