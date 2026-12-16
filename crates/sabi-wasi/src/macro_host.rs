//! Native Wasmtime proc-macro host behind the `/macro-host` WASI virtual device.
//!
//! When mounted at `/macro-host` via [`crate::Files::place_device`], `analyse.wasm` streams each proc-macro
//! invocation (`SMH1` header with 32-byte module digest and environment variables, followed by framed stdin/stdout)
//! to this host instead of interpreting `proc_macro.wasm` inside `wasmi`. Because all traffic crosses standard
//! `wasi_snapshot_preview1` file descriptors, `analyse.wasm` keeps zero non-WASI imports and falls back cleanly
//! to `wasmi` on hosts (such as browsers) that do not mount `/macro-host`.

use crate::device::{HostStream, StreamFactory};
use crate::errno::Errno;
use crate::files::Files;
use crate::{Exit, Wasi, expansion};
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read, Write};
use std::str;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use wasmtime::{Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap};

const MAGIC: &[u8; 4] = b"SMH1";
const HEADER_PREFIX_BYTES: usize = 4 + 32 + 4;
const MAX_ENV_VARS: usize = 65_536;
const DEFAULT_THREAD_STACK_BYTES: usize = 16 << 20;

const CHUNK_STDOUT: u8 = 0;
const CHUNK_EXITED_OK: u8 = 1;
const CHUNK_FAULT: u8 = 2;
const CHUNK_STDERR: u8 = 3;

/// Callback resolving a 32-byte module digest to a compiled [`wasmtime::Module`] for [`MacroHostConfig::engine`].
pub type ModuleLoader = Box<dyn Fn([u8; 32]) -> Result<Module, String> + Send + Sync>;

/// Factory producing a fresh `stderr` writer for each proc-macro invocation.
pub type StderrFactory = Box<dyn Fn() -> Box<dyn Write + Send> + Send + Sync>;

/// Configuration for [`WasmtimeMacroHost`].
pub struct MacroHostConfig {
    /// Caller-owned Wasmtime engine shared with the outer module (no duplicate engines).
    pub engine: Engine,
    /// Resolves a 32-byte `proc_macro.wasm` digest to a compiled module (for example from a shared LRU or `.cwasm`
    /// disk cache).
    pub load_module: ModuleLoader,
    /// Optional per-invocation linear memory limit enforced via [`wasmtime::StoreLimits`].
    pub memory_limit_bytes: Option<usize>,
    /// Optional per-invocation fuel budget (applied when `engine` has fuel consumption enabled).
    pub fuel_limit: Option<u64>,
    /// Optional native OS thread stack size in bytes for each nested proc-macro thread (defaults to 16 MiB).
    pub thread_stack_bytes: Option<usize>,
    /// Optional factory for each nested proc-macro's `stderr` stream. When `None` (default), `stderr` is framed
    /// back over `/macro-host` as `CHUNK_STDERR` chunks so `analyse.wasm` captures it into `AnalyseResult`.
    pub stderr_factory: Option<StderrFactory>,
}

/// Shared state held by each nested proc-macro Wasmtime [`Store`].
struct NestedState {
    wasi: Wasi<PipeReader, ChunkWriter, Box<dyn Write + Send>>,
    limits: StoreLimits,
}

impl AsMut<Wasi<PipeReader, ChunkWriter, Box<dyn Write + Send>>> for NestedState {
    fn as_mut(&mut self) -> &mut Wasi<PipeReader, ChunkWriter, Box<dyn Write + Send>> {
        &mut self.wasi
    }
}

struct SharedHost {
    config: MacroHostConfig,
    linker: Linker<NestedState>,
}

/// A [`StreamFactory`] that executes each opened `/macro-host` session as a native Wasmtime instance of the
/// requested proc-macro module under `sabi-wasi`.
#[derive(Clone)]
pub struct WasmtimeMacroHost {
    shared: Arc<SharedHost>,
}

impl fmt::Debug for WasmtimeMacroHost {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("WasmtimeMacroHost")
            .field("memory_limit_bytes", &self.shared.config.memory_limit_bytes)
            .field("fuel_limit", &self.shared.config.fuel_limit)
            .finish()
    }
}

impl WasmtimeMacroHost {
    /// Creates a reusable proc-macro host sharing `config.engine` and registering all 46 `wasi_snapshot_preview1`
    /// imports once on an internal linker.
    pub fn new(config: MacroHostConfig) -> wasmtime::Result<Self> {
        let mut linker = Linker::<NestedState>::new(&config.engine);
        crate::link(&mut linker)?;
        Ok(Self { shared: Arc::new(SharedHost { config, linker }) })
    }
}

impl StreamFactory for WasmtimeMacroHost {
    fn open(&self) -> Result<Box<dyn HostStream>, Errno> {
        Ok(Box::new(MacroHostStream {
            shared: Arc::clone(&self.shared),
            state: StreamState::ReadingHeader { buffer: Vec::new() },
        }))
    }
}

struct ParsedHeader {
    digest: [u8; 32],
    environment: Vec<(String, String)>,
}

/// Attempts to parse a complete `SMH1` header from `buffer`, returning `Ok(None)` when more bytes are needed.
fn parse_header(buffer: &[u8]) -> Result<Option<(ParsedHeader, usize)>, String> {
    if buffer.len() < HEADER_PREFIX_BYTES {
        return Ok(None);
    }
    if &buffer[0..4] != MAGIC {
        return Err("invalid /macro-host header magic".to_owned());
    }
    let mut digest = [0_u8; 32];
    digest.copy_from_slice(&buffer[4..36]);
    let env_count = u32::from_le_bytes([buffer[36], buffer[37], buffer[38], buffer[39]]) as usize;
    if env_count > MAX_ENV_VARS {
        return Err(format!("too many proc-macro environment variables: {env_count}"));
    }

    let mut offset = HEADER_PREFIX_BYTES;
    let mut environment = Vec::with_capacity(env_count);
    for _ in 0..env_count {
        if buffer.len() < offset + 4 {
            return Ok(None);
        }
        let len =
            u32::from_le_bytes([buffer[offset], buffer[offset + 1], buffer[offset + 2], buffer[offset + 3]]) as usize;
        offset += 4;
        let end = offset.checked_add(len).ok_or_else(|| "environment entry length overflow".to_owned())?;
        if buffer.len() < end {
            return Ok(None);
        }
        let entry = str::from_utf8(&buffer[offset..end])
            .map_err(|error| format!("non-UTF-8 proc-macro environment entry: {error}"))?;
        if let Some((name, value)) = entry.split_once('=') {
            environment.push((name.to_owned(), value.to_owned()));
        }
        offset = end;
    }
    Ok(Some((ParsedHeader { digest, environment }, offset)))
}

struct PipeInner {
    bytes: VecDeque<u8>,
    closed: bool,
}

#[derive(Clone)]
struct ChannelPipe {
    state: Arc<(Mutex<PipeInner>, Condvar)>,
}

impl ChannelPipe {
    fn new() -> Self {
        Self { state: Arc::new((Mutex::new(PipeInner { bytes: VecDeque::new(), closed: false }), Condvar::new())) }
    }

    fn push(&self, data: &[u8]) -> bool {
        if data.is_empty() {
            return true;
        }
        let (lock, notify) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.closed {
            return false;
        }
        guard.bytes.extend(data);
        drop(guard);
        notify.notify_all();
        true
    }

    fn close(&self) {
        let (lock, notify) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        guard.closed = true;
        drop(guard);
        notify.notify_all();
    }

    fn pop_blocking(&self, into: &mut [u8]) -> usize {
        if into.is_empty() {
            return 0;
        }
        let (lock, notify) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while guard.bytes.is_empty() && !guard.closed {
            guard = notify.wait(guard).unwrap_or_else(PoisonError::into_inner);
        }
        let take = into.len().min(guard.bytes.len());
        for slot in &mut into[..take] {
            if let Some(byte) = guard.bytes.pop_front() {
                *slot = byte;
            }
        }
        take
    }
}

struct PipeReader(ChannelPipe);

impl Read for PipeReader {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        Ok(self.0.pop_blocking(into))
    }
}

struct ChunkWriter {
    pipe: ChannelPipe,
    tag: u8,
}

impl ChunkWriter {
    fn new(pipe: ChannelPipe, tag: u8) -> Self {
        Self { pipe, tag }
    }

    fn push_chunk(&self, tag: u8, payload: &[u8]) -> bool {
        let Ok(len) = u32::try_from(payload.len()) else {
            return false;
        };
        let mut frame = Vec::with_capacity(5 + payload.len());
        frame.push(tag);
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(payload);
        self.pipe.push(&frame)
    }
}

impl Write for ChunkWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.push_chunk(self.tag, buf) {
            Ok(buf.len())
        } else {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "macro host stream closed"))
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum StreamState {
    ReadingHeader { buffer: Vec<u8> },
    Running { stdin: ChannelPipe, stdout: ChannelPipe, worker: Option<JoinHandle<()>> },
    Failed { stdout: ChannelPipe },
}

struct MacroHostStream {
    shared: Arc<SharedHost>,
    state: StreamState,
}

impl MacroHostStream {
    fn fail_with(&mut self, message: &str) {
        let stdout = ChannelPipe::new();
        let writer = ChunkWriter::new(stdout.clone(), CHUNK_FAULT);
        let _ = writer.push_chunk(CHUNK_FAULT, message.as_bytes());
        stdout.close();
        self.state = StreamState::Failed { stdout };
    }

    fn start_worker(&mut self, header: ParsedHeader, trailing: &[u8]) {
        let stdin = ChannelPipe::new();
        let stdout = ChannelPipe::new();
        let _ = stdin.push(trailing);

        let shared = Arc::clone(&self.shared);
        let worker_stdin = stdin.clone();
        let worker_stdout = stdout.clone();
        let stack_bytes = shared.config.thread_stack_bytes.unwrap_or(DEFAULT_THREAD_STACK_BYTES);
        let spawned =
            thread::Builder::new().name("sabi-macro-host".to_owned()).stack_size(stack_bytes).spawn(move || {
                let outcome = run_nested_macro(&shared, &header, worker_stdin, worker_stdout.clone());
                let writer = ChunkWriter::new(worker_stdout.clone(), CHUNK_STDOUT);
                match outcome {
                    Ok(()) => {
                        let _ = writer.push_chunk(CHUNK_EXITED_OK, &[]);
                    }
                    Err(message) => {
                        let _ = writer.push_chunk(CHUNK_FAULT, message.as_bytes());
                    }
                }
                worker_stdout.close();
            });
        match spawned {
            Ok(worker) => {
                self.state = StreamState::Running { stdin, stdout, worker: Some(worker) };
            }
            Err(error) => {
                self.fail_with(&format!("failed to spawn proc-macro host thread: {error}"));
            }
        }
    }
}

impl HostStream for MacroHostStream {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, Errno> {
        match &mut self.state {
            StreamState::ReadingHeader { buffer } => {
                buffer.extend_from_slice(bytes);
                match parse_header(buffer) {
                    Ok(None) => Ok(bytes.len()),
                    Ok(Some((header, consumed))) => {
                        let trailing = buffer[consumed..].to_vec();
                        self.start_worker(header, &trailing);
                        Ok(bytes.len())
                    }
                    Err(message) => {
                        self.fail_with(&message);
                        Ok(bytes.len())
                    }
                }
            }
            StreamState::Running { stdin, .. } => {
                let _ = stdin.push(bytes);
                Ok(bytes.len())
            }
            StreamState::Failed { .. } => Ok(bytes.len()),
        }
    }

    fn read(&mut self, into: &mut [u8]) -> Result<usize, Errno> {
        match &mut self.state {
            StreamState::ReadingHeader { .. } => Err(Errno::INVAL),
            StreamState::Running { stdout, .. } | StreamState::Failed { stdout } => Ok(stdout.pop_blocking(into)),
        }
    }
}

impl Drop for MacroHostStream {
    fn drop(&mut self) {
        if let StreamState::Running { stdin, stdout, worker } = &mut self.state {
            stdin.close();
            stdout.close();
            if let Some(handle) = worker.take() {
                let _ = handle.join();
            }
        }
    }
}

fn run_nested_macro(
    shared: &SharedHost,
    header: &ParsedHeader,
    stdin: ChannelPipe,
    stdout: ChannelPipe,
) -> Result<(), String> {
    let module = (shared.config.load_module)(header.digest)?;
    let stderr = shared
        .config
        .stderr_factory
        .as_ref()
        .map_or_else(|| Box::new(ChunkWriter::new(stdout.clone(), CHUNK_STDERR)) as Box<dyn Write + Send>, |f| f());
    let mut wasi = Wasi::with_streams(Files::new(), PipeReader(stdin), ChunkWriter::new(stdout, CHUNK_STDOUT), stderr);
    wasi.set_env(header.environment.iter().map(|(name, value)| (name.as_str(), value.as_str())));

    let mut limits_builder = StoreLimitsBuilder::new();
    if let Some(limit_bytes) = shared.config.memory_limit_bytes {
        limits_builder = limits_builder.memory_size(limit_bytes);
    }
    let limits = limits_builder.build();
    let mut store = Store::new(&shared.config.engine, NestedState { wasi, limits });
    if shared.config.memory_limit_bytes.is_some() {
        store.limiter(|state| &mut state.limits);
    }
    if let Some(fuel) = shared.config.fuel_limit {
        store.set_fuel(fuel).map_err(|error| format!("failed to set proc-macro fuel limit: {error}"))?;
    }

    let instance = shared
        .linker
        .instantiate(&mut store, &module)
        .map_err(|error| format!("failed to instantiate proc-macro module: {error:#}"))?;
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .map_err(|error| format!("proc-macro module exports no `_start`: {error:#}"))?;

    match start.call(&mut store, ()) {
        Ok(()) => Ok(()),
        Err(error) => ended(&error, shared.config.fuel_limit),
    }
}

/// How a program that did not return from `_start` ended, in the words the interpreter inside `analyse.wasm` has for
/// it: a trap's own text, without the name of the engine or its backtrace.
fn ended(error: &wasmtime::Error, fuel_limit: Option<u64>) -> Result<(), String> {
    match error.downcast_ref::<Exit>() {
        Some(Exit(0)) => return Ok(()),
        Some(Exit(status)) => return Err(expansion::exited(*status)),
        None => {}
    }

    let reason = match (error.downcast_ref::<Trap>(), fuel_limit) {
        (Some(Trap::OutOfFuel), Some(fuel)) => expansion::out_of_fuel(fuel),
        (Some(trap), _) => trap.to_string().trim_start_matches("wasm trap: ").to_owned(),
        (None, _) => error.root_cause().to_string(),
    };
    Err(reason)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::{CHUNK_FAULT, MAGIC, MacroHostConfig, WasmtimeMacroHost, parse_header};
    use crate::device::{MACRO_HOST_PATH, StreamFactory};
    use crate::{Files, SliceMemory, Wasi, calls};
    use std::io;
    use wasmtime::Engine;

    fn sample_header(digest: [u8; 32], env: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&digest);
        out.extend_from_slice(&u32::try_from(env.len()).unwrap().to_le_bytes());
        for entry in env {
            out.extend_from_slice(&u32::try_from(entry.len()).unwrap().to_le_bytes());
            out.extend_from_slice(entry.as_bytes());
        }
        out
    }

    #[test]
    fn parses_complete_and_partial_headers_with_trailing_stdin() {
        let digest = [0xab; 32];
        let mut bytes = sample_header(digest, &["FOO=bar", "EMPTY="]);
        let header_len = bytes.len();
        bytes.extend_from_slice(b"trailing");

        for split in 0..header_len {
            assert!(parse_header(&bytes[..split]).unwrap().is_none());
        }
        let (parsed, consumed) = parse_header(&bytes).unwrap().unwrap();
        assert_eq!(consumed, header_len);
        assert_eq!(parsed.digest, digest);
        assert_eq!(parsed.environment, vec![("FOO".to_owned(), "bar".to_owned()), ("EMPTY".to_owned(), String::new())]);
    }

    #[test]
    fn host_device_opens_and_reports_loader_fault_cleanly() {
        let host = WasmtimeMacroHost::new(MacroHostConfig {
            engine: Engine::default(),
            load_module: Box::new(|_| Err("module not cached".to_owned())),
            memory_limit_bytes: Some(1 << 20),
            fuel_limit: None,
            thread_stack_bytes: None,
            stderr_factory: None,
        })
        .unwrap();

        let mut files = Files::new();
        files.place_device(Files::ROOT, MACRO_HOST_PATH, Box::new(host));
        let mut wasi = Wasi::with_streams(files, io::empty(), io::sink(), io::sink());
        wasi.preopen("/", Files::ROOT);

        // Open `/macro-host` via WASI path_open (fd 3 is `/` preopen).
        let mut mem = [0_u8; 512];
        let name = MACRO_HOST_PATH.as_bytes();
        mem[64..64 + name.len()].copy_from_slice(name);
        let mut guest = SliceMemory::new(&mut mem);
        calls::path_open(&mut guest, &mut wasi, 3, 0, 64, u32::try_from(name.len()).unwrap(), 0, u64::MAX, 0, 0, 16)
            .unwrap();
        let fd = u32::from_le_bytes(mem[16..20].try_into().unwrap());

        let header = sample_header([0x11; 32], &["A=1"]);
        mem[128..128 + header.len()].copy_from_slice(&header);
        mem[0..4].copy_from_slice(&128_u32.to_le_bytes());
        mem[4..8].copy_from_slice(&u32::try_from(header.len()).unwrap().to_le_bytes());
        let mut guest = SliceMemory::new(&mut mem);
        calls::fd_write(&mut guest, &mut wasi, fd, 0, 1, 16).unwrap();

        // Read back the CHUNK_FAULT frame produced by the loader error.
        mem[0..4].copy_from_slice(&256_u32.to_le_bytes());
        mem[4..8].copy_from_slice(&128_u32.to_le_bytes());
        let mut guest = SliceMemory::new(&mut mem);
        calls::fd_read(&mut guest, &mut wasi, fd, 0, 1, 16).unwrap();
        let read = u32::from_le_bytes(mem[16..20].try_into().unwrap()) as usize;
        assert!(read >= 5);
        assert_eq!(mem[256], CHUNK_FAULT);
        let msg_len = u32::from_le_bytes(mem[257..261].try_into().unwrap()) as usize;
        assert_eq!(&mem[261..261 + msg_len], b"module not cached");

        let mut guest = SliceMemory::new(&mut mem);
        calls::fd_close(&mut guest, &mut wasi, fd).unwrap();
        let other = WasmtimeMacroHost::new(MacroHostConfig {
            engine: Engine::default(),
            load_module: Box::new(|_| Err(String::new())),
            memory_limit_bytes: None,
            fuel_limit: None,
            thread_stack_bytes: None,
            stderr_factory: None,
        })
        .unwrap();
        assert!(StreamFactory::open(&other).is_ok());
    }
    #[test]
    fn default_stderr_streams_chunk_stderr_frames() {
        let pipe = super::ChannelPipe::new();
        let mut stderr_writer = super::ChunkWriter::new(pipe.clone(), super::CHUNK_STDERR);
        io::Write::write_all(&mut stderr_writer, b"debug-line\n").unwrap();
        let mut stdout_writer = super::ChunkWriter::new(pipe.clone(), super::CHUNK_STDOUT);
        io::Write::write_all(&mut stdout_writer, b"ok").unwrap();
        pipe.close();

        let mut buf = [0_u8; 64];
        let mut all = Vec::new();
        loop {
            let n = pipe.pop_blocking(&mut buf);
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buf[..n]);
        }
        assert_eq!(all[0], super::CHUNK_STDERR);
        let stderr_len = u32::from_le_bytes(all[1..5].try_into().unwrap()) as usize;
        assert_eq!(&all[5..5 + stderr_len], b"debug-line\n");
        let next = 5 + stderr_len;
        assert_eq!(all[next], super::CHUNK_STDOUT);
        let stdout_len = u32::from_le_bytes(all[next + 1..next + 5].try_into().unwrap()) as usize;
        assert_eq!(&all[next + 5..next + 5 + stdout_len], b"ok");
    }
}
