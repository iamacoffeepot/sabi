//! Macro host backed by the `/macro-host` WASI virtual device when mounted by a native Wasmtime host.
//!
//! Uses only standard `std::fs::OpenOptions` / `Read` / `Write` (pure `wasi_snapshot_preview1`, zero custom WASM
//! imports), falling back transparently to `wasmi` when `/macro-host` is absent (e.g. in browsers).

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::rc::Rc;

use sabi_contracts::frame;
use sabi_digest::Digest;
use sabi_macro_abi::step::{MacroStep, TokensRequest};
use sabi_macro_relay::host::{Fault, MacroProgram, Session};

use crate::framing::{Conversation, MacroFault};

const DEVICE_PATH: &str = "/macro-host";
const MAGIC: &[u8; 4] = b"SMH1";
const CHUNK_STDOUT: u8 = 0;
const CHUNK_EXITED_OK: u8 = 1;
const CHUNK_FAULT: u8 = 2;
const CHUNK_STDERR: u8 = 3;

/// Whether the host mounted `/macro-host` for native proc-macro execution.
#[must_use]
pub fn is_available() -> bool {
    Path::new(DEVICE_PATH).exists()
}

/// One macro program delegated to the host Wasmtime runner over `/macro-host`.
pub struct HostDeviceProgram {
    program: Digest,
}

impl HostDeviceProgram {
    #[must_use]
    pub fn new(program: Digest) -> Self {
        Self { program }
    }
}

#[derive(Clone)]
struct SharedFile(Rc<File>);

impl Read for SharedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(buf)
    }
}

impl Write for SharedFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self.0).flush()
    }
}

struct ChunkReader {
    file: SharedFile,
    pending: Vec<u8>,
    offset: usize,
    outcome: Rc<RefCell<Option<Result<(), String>>>>,
}

impl ChunkReader {
    fn new(file: SharedFile, outcome: Rc<RefCell<Option<Result<(), String>>>>) -> Self {
        Self { file, pending: Vec::new(), offset: 0, outcome }
    }
}

impl Read for ChunkReader {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if into.is_empty() {
            return Ok(0);
        }
        loop {
            if self.offset < self.pending.len() {
                let take = into.len().min(self.pending.len() - self.offset);
                into[..take].copy_from_slice(&self.pending[self.offset..self.offset + take]);
                self.offset += take;
                if self.offset == self.pending.len() {
                    self.pending.clear();
                    self.offset = 0;
                }
                return Ok(take);
            }

            let mut header = [0_u8; 5];
            match self.file.read_exact(&mut header) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(0),
                Err(error) => return Err(error),
            }
            let tag = header[0];
            let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
            let mut payload = vec![0_u8; len];
            if len > 0 {
                self.file.read_exact(&mut payload)?;
            }
            match tag {
                CHUNK_STDOUT => {
                    self.pending = payload;
                    self.offset = 0;
                }
                CHUNK_STDERR => {
                    if !payload.is_empty() {
                        let _ = io::stderr().write_all(&payload);
                        let _ = io::stderr().flush();
                    }
                }
                CHUNK_EXITED_OK => {
                    *self.outcome.borrow_mut() = Some(Ok(()));
                    return Ok(0);
                }
                CHUNK_FAULT => {
                    let message = String::from_utf8_lossy(&payload).into_owned();
                    *self.outcome.borrow_mut() = Some(Err(message));
                    return Ok(0);
                }
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unknown /macro-host chunk tag {other}"),
                    ));
                }
            }
        }
    }
}

struct HostDeviceSession {
    conversation: Conversation<SharedFile, ChunkReader>,
    outcome: Rc<RefCell<Option<Result<(), String>>>>,
}

impl HostDeviceSession {
    fn exchange(&mut self, payload: &[u8]) -> Result<MacroStep, Fault> {
        let outcome = &self.outcome;
        let mut stopped = || match outcome.borrow().as_ref() {
            Some(Ok(())) => Ok(()),
            Some(Err(message)) => Err(MacroFault::Ended(message.clone())),
            None => Err(MacroFault::Ended("the host macro session ended without status".to_owned())),
        };
        let step = self.conversation.exchange(payload, &mut stopped);
        let printed = self.conversation.take_printed();
        if !printed.is_empty() {
            let _ = io::stdout().write_all(&printed);
        }
        step.map_err(|fault| Fault::new(format!("the macro program's run failed: {fault}")))
    }
}

impl Session for HostDeviceSession {
    fn answer(&mut self, buffer: &[u8]) -> Result<MacroStep, Fault> {
        self.exchange(buffer)
    }
}

fn encode_header(program: Digest, request: &TokensRequest) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 32 + 4 + request.environment.len() * 32);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(program.bytes());
    let env_count = u32::try_from(request.environment.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&env_count.to_le_bytes());
    for variable in &request.environment {
        let entry = format!("{}={}", variable.name, variable.value);
        let len = u32::try_from(entry.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(entry.as_bytes());
    }
    out
}

impl MacroProgram for HostDeviceProgram {
    fn start(&self, request: &TokensRequest) -> Result<(Box<dyn Session>, MacroStep), Fault> {
        let framed = frame(request).map_err(|error| Fault::new(format!("the request was refused: {error}")))?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(DEVICE_PATH)
            .map_err(|error| Fault::new(format!("cannot open {DEVICE_PATH}: {error}")))?;
        let mut shared = SharedFile(Rc::new(file));
        let header = encode_header(self.program, request);
        shared.write_all(&header).map_err(|error| Fault::new(format!("cannot write {DEVICE_PATH} header: {error}")))?;

        let outcome = Rc::new(RefCell::new(None));
        let reader = ChunkReader::new(shared.clone(), Rc::clone(&outcome));
        let mut session = HostDeviceSession { conversation: Conversation::new(shared, reader), outcome };
        let first = session.exchange(&framed)?;
        Ok((Box::new(session), first))
    }
}
