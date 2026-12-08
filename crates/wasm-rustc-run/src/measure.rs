//! Measures a `wasm32-wasip1` command module: the exact fuel of one run ([`measure_command`]), that fuel by
//! function ([`profile_command`]), and the processor time of runs without fuel ([`time_command`]), under the runner's
//! engine settings and its deterministic WASI.
//!
//! Fuel is Wasmtime's count of the instructions a run executes, so it is the same on any host and under any load:
//! two builds of one program compare by it to the unit.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Cursor, Write};
use std::thread;

use wasmtime::{Engine, Linker, Module, Store, Trap, Val};

use crate::engine::{self, Limits};
use crate::exec::{CommandEnd, CommandOutcome, SharedBuffer, THREAD_STACK_BYTES};
use crate::profile::{self, CALLS_PREFIX, FUEL_PREFIX, Function, SITES_PREFIX};
use crate::wasi::{self, Exit, Files, Wasi};

/// The fuel a measured run is given: more than any run burns, and below the `i64` the engine keeps it in.
const FUEL_BUDGET: u64 = 1 << 62;

/// One run of a module with its fuel counted.
pub struct Measured {
    pub outcome: CommandOutcome,
    pub fuel: u64,
}

/// One function's share of a profiled run.
pub struct Counted {
    pub function: Function,
    /// The fuel its own instructions burned, its callees' not included.
    pub fuel: u64,
    /// How many times it was entered.
    pub calls: u64,
    /// How many direct calls it made to the watched functions.
    pub watched_calls: u64,
}

/// A run measured whole and by function.
pub struct Profiled {
    /// The run of the module as given.
    pub measured: Measured,
    /// The run of the counting module, function by function, in index order.
    pub functions: Vec<Counted>,
    /// The counting run ended and wrote exactly as the measured run did.
    pub same_run: bool,
}

/// Runs of a module without fuel, each timed alone.
pub struct Timed {
    /// The first run's end and output; every run's is checked equal to it.
    pub outcome: CommandOutcome,
    /// The processor time of each run's `_start` call, in nanoseconds, in run order: compiling and instantiating are
    /// outside it.
    pub cpu_nanos: Vec<u64>,
    /// Every run ended and wrote as the first did.
    pub same_runs: bool,
}

/// Where an outside counter is told to count: around the last run's `_start` call only, or nowhere.
pub enum Window {
    /// No outside counter.
    Unmarked,
    /// `perf stat --control fifo:<control>,<ack> -D -1` counts only while the window is open: the runner writes
    /// `enable` just before the last run's `_start` call and `disable` just after it, each time waiting for perf's
    /// `ack`, so compiling, instantiating and the earlier runs are outside the count.
    Perf {
        /// perf's control fifo, open for writing.
        control: File,
        /// perf's acknowledgement fifo, open for reading.
        ack: BufReader<File>,
    },
}

impl Window {
    /// The window of a `perf stat` started with `--control fifo:<control>,<ack> -D -1`.
    ///
    /// # Errors
    ///
    /// Either fifo cannot be opened.
    pub fn perf(control: &str, ack: &str) -> Result<Self, String> {
        let control_file =
            OpenOptions::new().write(true).open(control).map_err(|error| format!("{control}: {error}"))?;
        let ack_file = File::open(ack).map_err(|error| format!("{ack}: {error}"))?;
        Ok(Self::Perf { control: control_file, ack: BufReader::new(ack_file) })
    }

    fn tell(&mut self, command: &str) -> Result<(), String> {
        let Self::Perf { control, ack } = self else {
            return Ok(());
        };
        writeln!(control, "{command}").map_err(|error| format!("telling perf to {command}: {error}"))?;
        let mut answer = String::new();
        ack.read_line(&mut answer).map_err(|error| format!("reading perf's answer to {command}: {error}"))?;
        // perf writes `ack\n` with its string's closing NUL, so the next answer starts with that NUL.
        let answered = answer.trim_matches(|letter: char| letter == '\0' || letter.is_whitespace());
        if answered == "ack" {
            return Ok(());
        }
        Err(format!("perf answered {command} with {answer:?}"))
    }
}

/// What one run left.
struct Ran {
    outcome: CommandOutcome,
    fuel: u64,
    counters: Vec<(String, u64)>,
    /// The processor time of the `_start` call.
    cpu_nanos: u64,
}

/// Runs `module_bytes` with `args` after its program name and `input` as its standard input, counting fuel.
///
/// # Errors
///
/// The module does not compile or instantiate. A trap is an outcome.
pub fn measure_command(module_bytes: &[u8], args: &[String], input: Vec<u8>) -> Result<Measured, String> {
    let ran = on_thread(module_bytes.to_vec(), args.to_vec(), input, Vec::new())?;
    Ok(Measured { outcome: ran.outcome, fuel: ran.fuel })
}

/// Runs `module_bytes` as [`measure_command`] does, then a copy rewritten to count fuel by function
/// ([`crate::profile`]), and each function's calls to the `watched` functions, on the same arguments and input.
///
/// # Errors
///
/// The module does not compile or instantiate, or is one the profiler does not read, or names no function `watched`
/// names.
pub fn profile_command(
    module_bytes: &[u8],
    args: &[String],
    input: &[u8],
    watched: &[String],
) -> Result<Profiled, String> {
    let instrumented = profile::instrument(module_bytes, watched)?;
    let measured = measure_command(module_bytes, args, input.to_vec())?;
    let counter_names = instrumented
        .functions
        .iter()
        .flat_map(|function| {
            [FUEL_PREFIX, CALLS_PREFIX, SITES_PREFIX].map(|prefix| format!("{prefix}{}", function.index))
        })
        .collect();
    let counting = on_thread(instrumented.bytes, args.to_vec(), input.to_vec(), counter_names)?;
    let same_run = counting.outcome == measured.outcome;

    let mut fuel_by_index = BTreeMap::new();
    let mut calls_by_index = BTreeMap::new();
    let mut watched_by_index = BTreeMap::new();
    for (name, value) in counting.counters {
        if let Some(index) = name.strip_prefix(FUEL_PREFIX) {
            fuel_by_index.insert(index.to_owned(), value);
        } else if let Some(index) = name.strip_prefix(CALLS_PREFIX) {
            calls_by_index.insert(index.to_owned(), value);
        } else if let Some(index) = name.strip_prefix(SITES_PREFIX) {
            watched_by_index.insert(index.to_owned(), value);
        }
    }
    let functions = instrumented
        .functions
        .into_iter()
        .map(|function| {
            let key = function.index.to_string();
            let fuel = fuel_by_index.get(&key).copied().unwrap_or_default();
            let calls = calls_by_index.get(&key).copied().unwrap_or_default();
            let watched_calls = watched_by_index.get(&key).copied().unwrap_or_default();
            Counted { function, fuel, calls, watched_calls }
        })
        .collect();
    Ok(Profiled { measured, functions, same_run })
}

/// Compiles `module_bytes` once with no fuel, as a module runs outside measurement, and runs it `runs` times, timing
/// each `_start` call alone by the processor time of the thread that makes it (the kernel's scheduler statistics:
/// time on a processor, not time waiting for one). Unlike fuel this is what the machine does, so it moves with the
/// box's load: compare the least of several runs, taken close together.
///
/// `window` is opened around the last run's `_start` call only (an outside counter such as `perf stat` counts that run
/// and nothing else; the runs before it warm memory and caches).
///
/// # Errors
///
/// The module does not compile or instantiate, the thread's scheduler statistics cannot be read, or the window's
/// counter does not answer.
pub fn time_command(
    module_bytes: &[u8],
    args: &[String],
    input: &[u8],
    runs: usize,
    window: Window,
) -> Result<Timed, String> {
    let (bytes, args, input) = (module_bytes.to_vec(), args.to_vec(), input.to_vec());
    thread::Builder::new()
        .name("wasm-rustc-time".to_owned())
        .stack_size(THREAD_STACK_BYTES)
        .spawn(move || time_runs(&bytes, &args, &input, runs, window))
        .map_err(|error| format!("starting time thread: {error}"))?
        .join()
        .unwrap_or_else(|_| Err("time thread panicked".to_owned()))
}

fn time_runs(
    module_bytes: &[u8],
    args: &[String],
    input: &[u8],
    runs: usize,
    mut window: Window,
) -> Result<Timed, String> {
    let engine: Engine = engine::engine(Limits { fuel: None, memory_limit_bytes: None })
        .map_err(|fault| format!("building time engine: {}", fault.detail))?;
    let module = Module::new(&engine, module_bytes).map_err(|error| format!("compiling module: {error:#}"))?;
    let mut unmarked = Window::Unmarked;
    let first_window = if runs == 1 {
        &mut window
    } else {
        &mut unmarked
    };
    let first = execute(&engine, &module, args, input.to_vec(), &[], None, first_window)?;
    let mut cpu_nanos = vec![first.cpu_nanos];
    let mut same_runs = true;
    for run_index in 1..runs {
        let marked = if run_index + 1 == runs {
            &mut window
        } else {
            &mut unmarked
        };
        let ran = execute(&engine, &module, args, input.to_vec(), &[], None, marked)?;
        same_runs &= ran.outcome == first.outcome;
        cpu_nanos.push(ran.cpu_nanos);
    }
    Ok(Timed { outcome: first.outcome, cpu_nanos, same_runs })
}

/// The processor time the calling thread has had, in nanoseconds: the first field of its `schedstat`.
///
/// The kernel brings a running thread's total up to date only at a scheduler tick or a switch, so a plain read steps
/// by the tick (1 ms on the box). Yielding first passes through the scheduler, which accounts the time up to now: the
/// read is then exact to the nanosecond (measured: a 3.3 ms spin read 3.0 or 4.0 ms plain, 3.32 ms after a yield).
fn thread_cpu_nanos() -> Result<u64, String> {
    thread::yield_now();
    let text = fs::read_to_string("/proc/thread-self/schedstat")
        .map_err(|error| format!("reading the thread's scheduler statistics: {error}"))?;
    let first = text.split_whitespace().next().unwrap_or_default();
    first.parse().map_err(|_| format!("the thread's scheduler statistics do not start with a number: {text}"))
}

/// One run on a thread with the runner's stack: with fuel counted when `counter_names` is empty, else without fuel and
/// with the value of each named counter global read at the end.
fn on_thread(bytes: Vec<u8>, args: Vec<String>, input: Vec<u8>, counter_names: Vec<String>) -> Result<Ran, String> {
    thread::Builder::new()
        .name("wasm-rustc-measure".to_owned())
        .stack_size(THREAD_STACK_BYTES)
        .spawn(move || run(&bytes, &args, input, &counter_names))
        .map_err(|error| format!("starting measure thread: {error}"))?
        .join()
        .unwrap_or_else(|_| Err("measure thread panicked".to_owned()))
}

fn run(module_bytes: &[u8], args: &[String], input: Vec<u8>, counter_names: &[String]) -> Result<Ran, String> {
    let fuel = counter_names.is_empty();
    let budget = fuel.then_some(FUEL_BUDGET);
    let engine: Engine = engine::engine(Limits { fuel: budget, memory_limit_bytes: None })
        .map_err(|fault| format!("building measure engine: {}", fault.detail))?;
    let module = Module::new(&engine, module_bytes).map_err(|error| format!("compiling module: {error:#}"))?;
    execute(&engine, &module, args, input, counter_names, budget, &mut Window::Unmarked)
}

/// One run of a compiled module: with `budget` as its fuel when given, each named counter global read at the end, and
/// `window` open around the `_start` call alone.
fn execute(
    engine: &Engine,
    module: &Module,
    args: &[String],
    input: Vec<u8>,
    counter_names: &[String],
    budget: Option<u64>,
    window: &mut Window,
) -> Result<Ran, String> {
    let stdout = SharedBuffer::default();
    let stderr = SharedBuffer::default();
    let mut wasi =
        Wasi::new(Files::new(), Box::new(Cursor::new(input)), Box::new(stdout.clone()), Box::new(stderr.clone()));
    for arg in args {
        wasi.argument(arg);
    }
    let mut store = Store::new(engine, engine::State::new(wasi, None));
    if let Some(budget) = budget {
        store.set_fuel(budget).map_err(|error| format!("setting fuel: {error:#}"))?;
    }

    let mut linker = Linker::new(engine);
    wasi::link(&mut linker).map_err(|error| format!("linking wasi: {error:#}"))?;
    let instance = linker.instantiate(&mut store, module).map_err(|error| format!("instantiating: {error:#}"))?;
    let entry = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .map_err(|error| format!("missing `_start` export: {error:#}"))?;

    let started_nanos = thread_cpu_nanos()?;
    window.tell("enable")?;
    let called = entry.call(&mut store, ());
    window.tell("disable")?;
    let cpu_nanos = thread_cpu_nanos()?.saturating_sub(started_nanos);
    let end = match called {
        Ok(()) => CommandEnd::Exited(0),
        Err(error) => match (error.downcast_ref::<Exit>(), error.downcast_ref::<Trap>()) {
            (Some(Exit(code)), _) => CommandEnd::Exited(*code),
            (None, Some(trap)) => CommandEnd::Trapped { reason: trap.to_string() },
            (None, None) => return Err(format!("module failed without a trap: {error:#}")),
        },
    };
    let burned = match budget {
        Some(budget) => budget - store.get_fuel().map_err(|error| format!("reading fuel: {error:#}"))?,
        None => 0,
    };

    let counters = counter_names
        .iter()
        .map(|name| {
            let global = instance.get_global(&mut store, name);
            let value = match global.map(|global| global.get(&mut store)) {
                Some(Val::I64(value)) => value.cast_unsigned(),
                _ => 0,
            };
            (name.clone(), value)
        })
        .collect();

    Ok(Ran {
        outcome: CommandOutcome { end, stdout: stdout.take(), stderr: stderr.take() },
        fuel: burned,
        counters,
        cpu_nanos,
    })
}
