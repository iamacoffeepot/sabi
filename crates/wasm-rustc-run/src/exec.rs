//! Direct execution helpers for compiled WebAssembly modules under the runner's exact Wasmtime settings:
//! - [`ProbeEngine`]: runs a `wasm32-unknown-unknown` corpus module (`rp_main`, `rp_out_len`, `rp_out_byte`).
//! - [`exec_command`]: runs a `wasm32-wasip1` command module (`_start`) with captured stdout/stderr and exit code.

use std::io;
use std::mem;
use std::sync::{Arc, Mutex};
use std::thread;

use wasmtime::{Engine, Linker, Module, Store, Trap};

use crate::engine::{self, Limits};
use crate::wasi::{self, Exit, Files, Wasi};

/// Native thread stack given to executed modules (`MAX_WASM_STACK_BYTES + HOST_STACK_MARGIN_BYTES`).
pub const THREAD_STACK_BYTES: usize = (64 << 20) + (16 << 20);

/// Result of running a `wasm32-unknown-unknown` corpus probe module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// `rp_main` returned cleanly and the output buffer was read via `rp_out_len` / `rp_out_byte`.
    Returned {
        /// Return value of `rp_main`.
        value: u64,
        /// Output bytes read via `rp_out_byte(0..rp_out_len())`.
        buffer: Vec<u8>,
    },
    /// Execution trapped with a WebAssembly trap.
    Trapped {
        /// Trap message reported by Wasmtime.
        reason: String,
    },
}

/// Reusable Wasmtime engine configured with the runner's exact deterministic settings and fuel metering.
pub struct ProbeEngine {
    engine: Engine,
}

impl ProbeEngine {
    /// Builds a [`ProbeEngine`] with the runner's exact deterministic engine settings and fuel enabled.
    ///
    /// # Errors
    ///
    /// Returns an error string if the underlying Wasmtime engine fails to construct.
    pub fn new() -> Result<Self, String> {
        let engine = engine::engine(Limits { fuel: Some(1), memory_limit_bytes: None })
            .map_err(|fault| format!("building probe engine: {}", fault.detail))?;
        Ok(Self { engine })
    }

    /// Compiles and runs `module_bytes` in a fresh instance, calling `rp_main`, `rp_out_len`, and `rp_out_byte`.
    ///
    /// # Errors
    ///
    /// Returns an error if the module fails to compile/instantiate, lacks the probe exports, or exhausts `fuel`.
    pub fn run(&self, module_bytes: &[u8], fuel: u64) -> Result<ProbeOutcome, String> {
        let engine = self.engine.clone();
        let bytes = module_bytes.to_vec();
        thread::Builder::new()
            .name("wasm-rustc-probe".to_owned())
            .stack_size(THREAD_STACK_BYTES)
            .spawn(move || run_probe_inner(&engine, &bytes, fuel))
            .map_err(|error| format!("starting probe thread: {error}"))?
            .join()
            .unwrap_or_else(|_| Err("probe thread panicked".to_owned()))
    }
}

fn run_probe_inner(engine: &Engine, module_bytes: &[u8], fuel: u64) -> Result<ProbeOutcome, String> {
    let module = Module::new(engine, module_bytes).map_err(|error| format!("compiling probe module: {error:#}"))?;
    let wasi = Wasi::new(Files::new(), Box::new(io::empty()), Box::new(io::sink()), Box::new(io::sink()));
    let state = engine::State::new(wasi, None);
    let mut store = Store::new(engine, state);
    store.set_fuel(fuel).map_err(|error| format!("setting probe fuel: {error:#}"))?;

    let mut linker = Linker::new(engine);
    wasi::link(&mut linker).map_err(|error| format!("linking wasi for probe: {error:#}"))?;
    let instance =
        linker.instantiate(&mut store, &module).map_err(|error| format!("instantiating probe module: {error:#}"))?;

    let rp_main = instance
        .get_typed_func::<(), i64>(&mut store, "rp_main")
        .map_err(|error| format!("missing export `rp_main`: {error:#}"))?;
    let rp_out_len = instance
        .get_typed_func::<(), i32>(&mut store, "rp_out_len")
        .map_err(|error| format!("missing export `rp_out_len`: {error:#}"))?;
    let rp_out_byte = instance
        .get_typed_func::<i32, i32>(&mut store, "rp_out_byte")
        .map_err(|error| format!("missing export `rp_out_byte`: {error:#}"))?;

    let value = match rp_main.call(&mut store, ()) {
        Ok(returned) => returned.cast_unsigned(),
        Err(error) => return classify_probe_error(&error, fuel),
    };

    let length = match rp_out_len.call(&mut store, ()) {
        Ok(len) => usize::try_from(len).map_err(|_| format!("negative rp_out_len: {len}"))?,
        Err(error) => return classify_probe_error(&error, fuel),
    };

    let mut buffer = Vec::with_capacity(length);
    for index in 0..length {
        let index_i32 = i32::try_from(index).map_err(|_| format!("rp_out_len overflow: {index}"))?;
        let byte = match rp_out_byte.call(&mut store, index_i32) {
            Ok(word) => u8::try_from(word & 0xff).unwrap_or(0),
            Err(error) => return classify_probe_error(&error, fuel),
        };
        buffer.push(byte);
    }

    Ok(ProbeOutcome::Returned { value, buffer })
}

fn classify_probe_error(error: &wasmtime::Error, fuel: u64) -> Result<ProbeOutcome, String> {
    if matches!(error.downcast_ref::<Trap>(), Some(Trap::OutOfFuel)) {
        return Err(format!("ran out of fuel after {fuel} units; a corpus program must end"));
    }
    if let Some(trap) = error.downcast_ref::<Trap>() {
        return Ok(ProbeOutcome::Trapped { reason: trap.to_string() });
    }
    let detail = format!("{error:?}");
    if let Some((_, reason)) = detail.lines().find_map(|line| line.split_once("wasm trap: ")) {
        return Ok(ProbeOutcome::Trapped { reason: reason.trim().to_owned() });
    }
    Err(format!("wasmtime failed without a trap: {error:#}"))
}

/// How a `wasm32-wasip1` command module ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandEnd {
    /// It returned from `_start` (`0`) or called `proc_exit`.
    Exited(u32),
    /// It trapped (a Rust panic under `panic=abort` ends so). `reason` is the trap's code as Wasmtime words it,
    /// never the backtrace: the backtrace names function offsets and the module's own name, which differ between
    /// two builds of one program, so a comparison of two modules would always find it different.
    Trapped {
        /// The trap code's text, such as ``wasm `unreachable` instruction executed``.
        reason: String,
    },
}

/// Captured output of executing a `wasm32-wasip1` command module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutcome {
    /// How it ended.
    pub end: CommandEnd,
    /// Captured standard output bytes.
    pub stdout: Vec<u8>,
    /// Captured standard error bytes.
    pub stderr: Vec<u8>,
}

/// Shared writable buffer implementing `io::Write` for capturing guest stdout/stderr.
#[derive(Clone, Default)]
pub struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

impl SharedBuffer {
    pub fn take(&self) -> Vec<u8> {
        self.0.lock().map_or_default(|mut guard| mem::take(&mut *guard))
    }
}

impl io::Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut guard) = self.0.lock() {
            guard.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Executes a `wasm32-wasip1` command module (`_start`) under the runner's exact engine settings, with `args` after
/// the program name it already has and `environment` as its only variables.
///
/// # Errors
///
/// Returns an error if the module fails to compile or instantiate. A trap is an outcome, with what the module
/// wrote before it.
pub fn exec_command(
    module_bytes: &[u8],
    args: &[String],
    environment: &[(String, String)],
    fuel: Option<u64>,
) -> Result<CommandOutcome, String> {
    let bytes = module_bytes.to_vec();
    let extra = args.to_vec();
    let variables = environment.to_vec();
    thread::Builder::new()
        .name("wasm-rustc-exec".to_owned())
        .stack_size(THREAD_STACK_BYTES)
        .spawn(move || exec_command_inner(&bytes, &extra, &variables, fuel))
        .map_err(|error| format!("starting exec thread: {error}"))?
        .join()
        .unwrap_or_else(|_| Err("exec thread panicked".to_owned()))
}

fn exec_command_inner(
    module_bytes: &[u8],
    args: &[String],
    environment: &[(String, String)],
    fuel: Option<u64>,
) -> Result<CommandOutcome, String> {
    let limits = Limits { fuel, memory_limit_bytes: None };
    let engine = engine::engine(limits).map_err(|fault| format!("building exec engine: {}", fault.detail))?;
    let module = Module::new(&engine, module_bytes).map_err(|error| format!("compiling module: {error:#}"))?;

    let stdout_buf = SharedBuffer::default();
    let stderr_buf = SharedBuffer::default();
    let mut wasi =
        Wasi::new(Files::new(), Box::new(io::empty()), Box::new(stdout_buf.clone()), Box::new(stderr_buf.clone()));
    for arg in args {
        wasi.argument(arg);
    }
    for (name, value) in environment {
        wasi.variable(name, value);
    }

    let state = engine::State::new(wasi, None);
    let mut store = Store::new(&engine, state);
    if let Some(limit) = fuel {
        store.set_fuel(limit).map_err(|error| format!("setting fuel: {error:#}"))?;
    }

    let mut linker = Linker::new(&engine);
    wasi::link(&mut linker).map_err(|error| format!("linking wasi: {error:#}"))?;
    let instance =
        linker.instantiate(&mut store, &module).map_err(|error| format!("instantiating command module: {error:#}"))?;
    let entry = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .map_err(|error| format!("missing `_start` export: {error:#}"))?;

    let end = match entry.call(&mut store, ()) {
        Ok(()) => CommandEnd::Exited(0),
        Err(error) => match (error.downcast_ref::<Exit>(), error.downcast_ref::<Trap>()) {
            (Some(Exit(code)), _) => CommandEnd::Exited(*code),
            (None, Some(trap)) => CommandEnd::Trapped { reason: trap.to_string() },
            (None, None) => return Err(format!("module failed without a trap: {error:#}")),
        },
    };

    Ok(CommandOutcome { end, stdout: stdout_buf.take(), stderr: stderr_buf.take() })
}
