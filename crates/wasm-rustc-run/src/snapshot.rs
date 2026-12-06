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

use crate::engine::{self, Ended, Limits, State, Stop};
use crate::view::{Streams, View};
use crate::wasi::{self, Files, Wasi};
use crate::Fault;
use std::env;
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::time::Instant;
use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;
use std::collections::BTreeSet;
use wasm_rustc_contracts::{AnalyseInput, LibrarySet, TAG_BYTES, unframe};
use wasmtime::{Engine, Instance, Linker, Module, Mutability, Val};

/// The first step's entry.
pub const PREPARE: &str = "rp_analyse_prepare";

/// The second step's entry: the program's `main`, as `_start` calls it.
pub const MAIN: &str = "__main_void";

/// The runner's own environment variable naming the library sets to keep snapshots of, by digest, separated by
/// commas: in a pipeline, the sysroot sets its programs files name.
const SETS_VARIABLE: &str = "WASM_RUSTC_SNAPSHOT_SETS";

/// The unit the memory is compared and kept in.
const PAGE_BYTES: usize = 4096;

/// A wasm page.
const WASM_PAGE_BYTES: u64 = 65_536;

/// Written first in every snapshot file; raise the number when the format or what it keeps changes.
const MAGIC: &[u8] = b"wasm-rustc-snapshot-2\n";

/// The value of a kept global.
#[derive(Clone, Copy)]
pub enum Kept {
    I32(i32),
    I64(i64),
}

/// A kept state: what a fresh instance is given before its second step.
pub struct Snapshot {
    path: PathBuf,
    set: Digest,
    memory_bytes: u64,
    fuel_burned: u64,
    globals: Vec<(String, Kept)>,
    /// Runs of pages that differ from a fresh instance's memory: first page and count.
    runs: Vec<(u32, u32)>,
    /// Where in the file the first run's pages start.
    data_offset: u64,
}

/// The snapshot for a run of `module` on `input`: when the module has two steps and a set the runner's environment
/// names is wholly within the libraries of the input (an `AnalyseInput`), the largest such set's snapshot, read
/// from beside the store or made now. `None` means the run is fresh: no set named or none within the input's, a
/// module of one step, or a snapshot that could not be made (said on the runner's standard error).
///
/// Which set is chosen decides only how much of the input's metadata the first step has already read: the program
/// serves a library from the snapshot only when its metadata digest is one the first step checked.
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

fn kept_or_made(
    store: &Store,
    engine: &Engine,
    module: &Module,
    program: Digest,
    set: Digest,
    limits: Limits,
) -> Result<Snapshot, Fault> {
    let fuelled = if limits.fuel.is_some() { "fuel" } else { "plain" };
    let directory = store.root().join(".snapshots");
    let name = format!("{program}-{set}-{fuelled}-r{}", engine::SETTINGS_REVISION);
    let path = directory.join(format!("{name}.snapshot"));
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
    let made = make(store, engine, module, set, limits)?;
    let declared = declared_mutable_globals(&store.path_of(program)).map_err(Fault::runner)?;
    if declared != made.globals.len() {
        return Err(Fault::runner(format!(
            "the module has {declared} mutable globals and exports {}: a snapshot could not keep them all",
            made.globals.len()
        )));
    }
    let partial = directory.join(format!("{name}-{}.partial", process::id()));
    write(&partial, program, set, &made).map_err(Fault::runner)?;
    fs::rename(&partial, &path).map_err(Fault::runner)?;
    eprintln!(
        "wasm-rustc-run: made snapshot program={program} set={set} memory_bytes={} kept_pages={} millis={}",
        made.memory_bytes,
        made.pages.len(),
        started.elapsed().as_millis()
    );
    Snapshot::read(&path, program, set).map_err(|error| Fault::runner(format!("reading the snapshot just written: {error}")))
}

/// The state the first step left, before it is written.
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
    let (made, wasi) = engine::on_thread(engine, module, move |engine, module| first_step(engine, module, wasi, limits))?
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
    let fuel_burned = match limits.fuel {
        Some(fuel) => fuel - store.get_fuel().map_err(Fault::runner)?,
        None => 0,
    };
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
        let differs = match fresh_bytes.get(start..start + page.len()) {
            Some(fresh_page) => fresh_page != page,
            None => page.iter().any(|byte| *byte != 0),
        };
        if differs {
            let index = u32::try_from(index).map_err(Fault::runner)?;
            pages.push((index, page.to_vec()));
        }
    }
    Ok(Made { memory_bytes: bytes.len() as u64, fuel_burned, globals, pages })
}

/// Every mutable global the module exports, with its value.
fn mutable_globals(
    module: &Module,
    store: &mut wasmtime::Store<State>,
    instance: &Instance,
) -> Result<Vec<(String, Kept)>, Fault> {
    let mut globals = Vec::new();
    for export in module.exports() {
        let Some(global) = export.ty().global().cloned() else { continue };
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

fn write(path: &Path, program: Digest, set: Digest, made: &Made) -> io::Result<()> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for (index, _) in &made.pages {
        match runs.last_mut() {
            Some((first, count)) if *first + *count == *index => *count += 1,
            _ => runs.push((*index, 1)),
        }
    }
    let mut file = io::BufWriter::new(fs::File::create(path)?);
    file.write_all(MAGIC)?;
    file.write_all(program.to_string().as_bytes())?;
    file.write_all(set.to_string().as_bytes())?;
    file.write_all(&made.memory_bytes.to_le_bytes())?;
    file.write_all(&made.fuel_burned.to_le_bytes())?;
    file.write_all(&(made.globals.len() as u32).to_le_bytes())?;
    for (name, value) in &made.globals {
        let (kind, bits) = match value {
            Kept::I32(value) => (0u8, u64::from(*value as u32)),
            Kept::I64(value) => (1u8, *value as u64),
        };
        file.write_all(&(name.len() as u32).to_le_bytes())?;
        file.write_all(name.as_bytes())?;
        file.write_all(&[kind])?;
        file.write_all(&bits.to_le_bytes())?;
    }
    file.write_all(&(runs.len() as u32).to_le_bytes())?;
    let mut written = MAGIC.len() + 128 + 8 + 8 + 4 + 4 + runs.len() * 8;
    written += made.globals.iter().map(|(name, _)| 4 + name.len() + 1 + 8).sum::<usize>();
    for (first, count) in &runs {
        file.write_all(&first.to_le_bytes())?;
        file.write_all(&count.to_le_bytes())?;
    }
    // The pages start on a page boundary of the file, so that a run of them can be mapped from it.
    file.write_all(&vec![0; written.next_multiple_of(PAGE_BYTES) - written])?;
    for (_, page) in &made.pages {
        file.write_all(page)?;
    }
    file.flush()?;
    file.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()
}

impl Snapshot {
    /// The library set whose state this is.
    #[must_use]
    pub const fn set(&self) -> Digest {
        self.set
    }

    /// The header of a snapshot file; its pages are read straight into an instance's memory by [`Snapshot::give`].
    fn read(path: &Path, program: Digest, set: Digest) -> io::Result<Self> {
        let mut file = io::BufReader::new(fs::File::open(path)?);
        let mut magic = vec![0; MAGIC.len()];
        file.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(io::Error::other("not a snapshot of this format"));
        }
        let mut digests = [0; 128];
        file.read_exact(&mut digests)?;
        let named = [program.to_string(), set.to_string()].concat();
        if digests.as_slice() != named.as_bytes() {
            return Err(io::Error::other("the snapshot is of another program or set than its name states"));
        }
        let memory_bytes = read_u64(&mut file)?;
        let fuel_burned = read_u64(&mut file)?;
        let mut globals = Vec::new();
        for _ in 0..read_u32(&mut file)? {
            let mut name = vec![0; read_u32(&mut file)? as usize];
            file.read_exact(&mut name)?;
            let name = String::from_utf8(name).map_err(io::Error::other)?;
            let mut kind = [0];
            file.read_exact(&mut kind)?;
            let bits = read_u64(&mut file)?;
            let value = match kind[0] {
                0 => Kept::I32(bits as u32 as i32),
                1 => Kept::I64(bits as i64),
                _ => return Err(io::Error::other("a global of unknown kind")),
            };
            globals.push((name, value));
        }
        let mut runs = Vec::new();
        for _ in 0..read_u32(&mut file)? {
            runs.push((read_u32(&mut file)?, read_u32(&mut file)?));
        }
        let data_offset = file.stream_position()?.next_multiple_of(PAGE_BYTES as u64);
        let pages: u64 = runs.iter().map(|(_, count)| u64::from(*count)).sum();
        let expected = data_offset + pages * PAGE_BYTES as u64;
        if fs::metadata(path)?.len() != expected {
            return Err(io::Error::other("the snapshot's length is not the one its header states"));
        }
        Ok(Self { path: path.to_path_buf(), set, memory_bytes, fuel_burned, globals, runs, data_offset })
    }

    /// Gives a fresh instance the kept state: its memory grown to the kept size and the kept pages written, its
    /// globals set, and its fuel lowered by what the first step burned.
    fn give(&self, store: &mut wasmtime::Store<State>, instance: &Instance, limits: Limits) -> Result<(), Fault> {
        if let Some(fuel) = limits.fuel {
            store.set_fuel(fuel.saturating_sub(self.fuel_burned)).map_err(Fault::runner)?;
        }
        let memory = memory(store, instance)?;
        let now = memory.data_size(&*store) as u64;
        if self.memory_bytes > now {
            memory.grow(&mut *store, (self.memory_bytes - now) / WASM_PAGE_BYTES).map_err(Fault::runner)?;
        }
        let file = fs::File::open(&self.path).map_err(Fault::runner)?;
        let base = memory.data_ptr(&*store);
        let size = memory.data_size(&*store);
        let mut offset = self.data_offset;
        for (first, count) in &self.runs {
            let start = *first as usize * PAGE_BYTES;
            let length = *count as usize * PAGE_BYTES;
            if start + length > size {
                return Err(Fault::runner("a kept page outside the memory"));
            }
            // SAFETY: the range is inside the memory's accessible bytes (checked above), whose pages the engine
            // maps readable and writable; it is replaced by a private mapping of the same protection, so the
            // engine's view of the memory is unchanged and a write copies the page, never touching the file. No
            // other reference to the memory's bytes is alive across this call.
            unsafe { map_private(&file, base.add(start), length, offset) }.map_err(Fault::runner)?;
            offset += length as u64;
        }
        for (name, value) in &self.globals {
            let global = instance
                .get_global(&mut *store, name)
                .ok_or_else(|| Fault::runner(format!("no global {name}")))?;
            let value = match value {
                Kept::I32(value) => Val::I32(*value),
                Kept::I64(value) => Val::I64(*value),
            };
            global.set(&mut *store, value).map_err(Fault::runner)?;
        }
        Ok(())
    }
}

/// Maps `length` bytes of `file` from `offset`, private and copy-on-write, at `address`, replacing what was there.
///
/// # Safety
///
/// `address..address + length` must be page-aligned memory this process owns, readable and writable, with no
/// reference to it alive.
#[cfg(unix)]
unsafe fn map_private(file: &fs::File, address: *mut u8, length: usize, offset: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const MAP_PRIVATE: i32 = 2;
    const MAP_FIXED: i32 = 0x10;
    unsafe extern "C" {
        fn mmap(address: *mut u8, length: usize, protection: i32, flags: i32, descriptor: i32, offset: i64) -> *mut u8;
    }
    let offset = i64::try_from(offset).map_err(io::Error::other)?;
    // SAFETY: as the caller promises; `mmap` is the platform's own.
    let mapped = unsafe {
        mmap(address, length, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED, file.as_raw_fd(), offset)
    };
    if mapped != address {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read_u32(file: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    file.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(file: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

/// Runs the program's second step in `wasi`'s world from `snapshot`: as [`engine::run`] runs `_start`.
pub fn run(
    engine: &Engine,
    module: &Module,
    snapshot: Snapshot,
    wasi: Wasi,
    limits: Limits,
) -> Result<(Stop, Wasi, u64), Fault> {
    let guest = engine::on_thread(engine, module, move |engine, module| second_step(engine, module, &snapshot, wasi, limits))?;
    guest.join().map_err(|_| Fault::runner("the runner panicked while the program ran"))?
}

fn second_step(
    engine: &Engine,
    module: &Module,
    snapshot: &Snapshot,
    wasi: Wasi,
    limits: Limits,
) -> Result<(Stop, Wasi, u64), Fault> {
    let (mut store, instance) = instantiate(engine, module, wasi, limits)?;
    snapshot.give(&mut store, &instance, limits)?;
    let started = call_main(&mut store, &instance);
    let State { mut wasi, memory_bytes, .. } = store.into_data();
    let stop = engine::stopped(started, &mut wasi);
    Ok((stop, wasi, memory_bytes))
}

/// Calls `main` as `_start` does: a status other than 0 is the exit `_start` would make with it.
pub fn call_main(store: &mut wasmtime::Store<State>, instance: &Instance) -> Result<(), Ended> {
    let main = instance.get_typed_func::<(), i32>(&mut *store, MAIN).map_err(Ended::NeverRan)?;
    match main.call(&mut *store, ()) {
        Ok(0) => Ok(()),
        Ok(status) => Err(Ended::Stopped(wasmtime::Error::new(wasi::Exit(status as u32)))),
        Err(error) => Err(Ended::Stopped(error)),
    }
}

/// How many mutable globals the module at `path` (a framed `Module` artifact) declares or imports: read from its
/// global and import sections, which come before its code.
fn declared_mutable_globals(path: &Path) -> io::Result<usize> {
    let mut file = io::BufReader::new(fs::File::open(path)?);
    let mut skipped = vec![0; TAG_BYTES + 8];
    file.read_exact(&mut skipped)?;
    let mut count = 0;
    loop {
        let mut id = [0];
        if file.read(&mut id)? == 0 {
            return Ok(count);
        }
        let size = leb(&mut file)? as usize;
        let mut section = vec![0; size];
        file.read_exact(&mut section)?;
        let mut bytes = section.as_slice();
        match id[0] {
            2 => {
                for _ in 0..leb(&mut bytes)? {
                    for _ in 0..2 {
                        let length = leb(&mut bytes)? as usize;
                        bytes = bytes.get(length..).ok_or_else(|| io::Error::other("a short import"))?;
                    }
                    match byte(&mut bytes)? {
                        0 | 4 => drop(leb(&mut bytes)?),
                        1 => {
                            byte(&mut bytes)?;
                            limits(&mut bytes)?;
                        }
                        2 => limits(&mut bytes)?,
                        3 => {
                            value_type(&mut bytes)?;
                            count += usize::from(byte(&mut bytes)? == 1);
                        }
                        kind => return Err(io::Error::other(format!("an import of kind {kind}"))),
                    }
                }
            }
            6 => {
                for _ in 0..leb(&mut bytes)? {
                    value_type(&mut bytes)?;
                    count += usize::from(byte(&mut bytes)? == 1);
                    constant(&mut bytes)?;
                }
            }
            // The code section: no global is declared after it.
            10 => return Ok(count),
            _ => {}
        }
    }
}

fn byte(bytes: &mut &[u8]) -> io::Result<u8> {
    let (first, rest) = bytes.split_first().ok_or_else(|| io::Error::other("a short section"))?;
    *bytes = rest;
    Ok(*first)
}

fn leb(bytes: &mut impl Read) -> io::Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let mut next = [0];
        bytes.read_exact(&mut next)?;
        value |= u64::from(next[0] & 0x7f) << shift;
        if next[0] < 0x80 {
            return Ok(value);
        }
    }
    Err(io::Error::other("a LEB128 number too long"))
}

fn limits(bytes: &mut &[u8]) -> io::Result<()> {
    let flags = byte(bytes)?;
    leb(bytes)?;
    if flags & 1 == 1 {
        leb(bytes)?;
    }
    Ok(())
}

/// A numeric or vector value type; a global of a reference type is refused, as a snapshot cannot keep it.
fn value_type(bytes: &mut &[u8]) -> io::Result<()> {
    match byte(bytes)? {
        0x7f | 0x7e | 0x7d | 0x7c | 0x7b => Ok(()),
        other => Err(io::Error::other(format!("a global of value type {other:#x}"))),
    }
}

/// A constant expression, to its `end`.
fn constant(bytes: &mut &[u8]) -> io::Result<()> {
    loop {
        match byte(bytes)? {
            0x0b => return Ok(()),
            0x41 | 0x42 | 0x23 | 0xd2 => drop(leb(bytes)?),
            0x43 => *bytes = bytes.get(4..).ok_or_else(|| io::Error::other("a short constant"))?,
            0x44 => *bytes = bytes.get(8..).ok_or_else(|| io::Error::other("a short constant"))?,
            0x6a | 0x6b | 0x6c | 0x7c | 0x7d | 0x7e => {}
            other => return Err(io::Error::other(format!("a constant instruction {other:#x}"))),
        }
    }
}
