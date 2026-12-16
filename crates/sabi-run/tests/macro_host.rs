//! Integration tests for [`sabi_wasi::WasmtimeMacroHost`] mounted at `/macro-host`.

#![allow(clippy::unwrap_used, reason = "integration tests")]

use sabi_wasi::{calls, expansion};
use sabi_wasi::{Files, MACRO_HOST_PATH, MacroHostConfig, SliceMemory, Wasi, WasmtimeMacroHost};
use std::io;
use wasmtime::{Config, Engine, Module};

const CHUNK_STDOUT: u8 = 0;
const CHUNK_EXITED_OK: u8 = 1;
const CHUNK_FAULT: u8 = 2;

fn unsigned(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            bytes.push(low);
            return bytes;
        }
        bytes.push(low | 0x80);
    }
}

fn name(text: &str) -> Vec<u8> {
    [unsigned(text.len() as u64), text.as_bytes().to_vec()].concat()
}

fn section(id: u8, body: &[u8]) -> Vec<u8> {
    [vec![id], unsigned(body.len() as u64), body.to_vec()].concat()
}

fn module(sections: &[Vec<u8>]) -> Vec<u8> {
    [b"\0asm\x01\0\0\0".to_vec(), sections.concat()].concat()
}

/// Builds a tiny WASI module that asserts `environ_sizes_get` reports `expected_env_count`, reads up to 4 bytes from
/// stdin, writes them back to stdout, and returns cleanly from `_start`.
fn echo_and_check_env_wasm(expected_env_count: u8) -> Vec<u8> {
    // Type 0: (i32, i32, i32, i32) -> i32  (fd_read, fd_write)
    // Type 1: (i32, i32) -> i32            (environ_sizes_get)
    // Type 2: () -> ()                     (_start)
    let types = section(1, &[3, 0x60, 4, 0x7f, 0x7f, 0x7f, 0x7f, 1, 0x7f, 0x60, 2, 0x7f, 0x7f, 1, 0x7f, 0x60, 0, 0]);
    let mut imports_body = vec![3];
    for (func_name, type_idx) in [("fd_read", 0_u8), ("fd_write", 0_u8), ("environ_sizes_get", 1_u8)] {
        imports_body.extend_from_slice(&name("wasi_snapshot_preview1"));
        imports_body.extend_from_slice(&name(func_name));
        imports_body.push(0x00);
        imports_body.push(type_idx);
    }
    let imports = section(2, &imports_body);
    let functions = section(3, &[1, 2]);
    let memory = section(5, &[1, 0x00, 1]);

    let mut exports_body = vec![2];
    exports_body.extend_from_slice(&name("memory"));
    exports_body.extend_from_slice(&[0x02, 0]);
    exports_body.extend_from_slice(&name("_start"));
    exports_body.extend_from_slice(&[0x00, 3]);
    let exports = section(7, &exports_body);

    let mut body = vec![0]; // 0 locals
    // environ_sizes_get(0, 4) -> drop
    body.extend_from_slice(&[0x41, 0, 0x41, 4, 0x10, 2, 0x1a]);
    // if i32.load(0) != expected_env_count { unreachable }
    body.extend_from_slice(&[0x41, 0, 0x28, 0x02, 0x00, 0x41, expected_env_count, 0x47, 0x04, 0x40, 0x00, 0x0b]);
    // Write read iovec at offset 16: { ptr: 256, len: 4 }
    body.extend_from_slice(&[0x41, 16, 0x41, 0x80, 0x02, 0x36, 0x02, 0x00]);
    body.extend_from_slice(&[0x41, 20, 0x41, 4, 0x36, 0x02, 0x00]);
    // fd_read(0, 16, 1, 24) -> drop
    body.extend_from_slice(&[0x41, 0, 0x41, 16, 0x41, 1, 0x41, 24, 0x10, 0, 0x1a]);
    // Write output iovec at offset 32: { ptr: 256, len: i32.load(24) }
    body.extend_from_slice(&[0x41, 32, 0x41, 0x80, 0x02, 0x36, 0x02, 0x00]);
    body.extend_from_slice(&[0x41, 36, 0x41, 24, 0x28, 0x02, 0x00, 0x36, 0x02, 0x00]);
    // fd_write(1, 32, 1, 40) -> drop
    body.extend_from_slice(&[0x41, 1, 0x41, 32, 0x41, 1, 0x41, 40, 0x10, 1, 0x1a]);
    body.push(0x0b);

    let mut code_body = vec![1];
    code_body.extend_from_slice(&unsigned(body.len() as u64));
    code_body.extend_from_slice(&body);
    let code = section(10, &code_body);
    module(&[types, imports, functions, memory, exports, code])
}

/// Builds a minimal WASI module requesting `initial_pages` of initial linear memory and doing nothing in `_start`.
fn initial_memory_wasm(initial_pages: u64) -> Vec<u8> {
    let types = section(1, &[1, 0x60, 0, 0]);
    let functions = section(3, &[1, 0]);
    let mut mem_body = vec![1, 0x00];
    mem_body.extend_from_slice(&unsigned(initial_pages));
    let memory = section(5, &mem_body);

    let mut exports_body = vec![2];
    exports_body.extend_from_slice(&name("memory"));
    exports_body.extend_from_slice(&[0x02, 0]);
    exports_body.extend_from_slice(&name("_start"));
    exports_body.extend_from_slice(&[0x00, 0]);
    let exports = section(7, &exports_body);

    let code = section(10, &[1, 2, 0, 0x0b]);
    module(&[types, functions, memory, exports, code])
}

/// Builds a WASI module that attempts `memory.grow(grow_pages)` and traps (`unreachable`) if growth succeeded instead
/// of returning `-1`.
fn assert_grow_refused_wasm(grow_pages: u8) -> Vec<u8> {
    let types = section(1, &[1, 0x60, 0, 0]);
    let functions = section(3, &[1, 0]);
    let memory = section(5, &[1, 0x00, 1]);

    let mut exports_body = vec![2];
    exports_body.extend_from_slice(&name("memory"));
    exports_body.extend_from_slice(&[0x02, 0]);
    exports_body.extend_from_slice(&name("_start"));
    exports_body.extend_from_slice(&[0x00, 0]);
    let exports = section(7, &exports_body);

    let body = vec![
        0, // 0 locals
        0x41, grow_pages, // i32.const grow_pages
        0x40, 0x00, // memory.grow 0
        0x41, 0x7f, // i32.const -1 (signed LEB128)
        0x47, // i32.ne
        0x04, 0x40, // if
        0x00, // unreachable
        0x0b, // end if
        0x0b, // end func
    ];
    let mut code_body = vec![1];
    code_body.extend_from_slice(&unsigned(body.len() as u64));
    code_body.extend_from_slice(&body);
    let code = section(10, &code_body);
    module(&[types, functions, memory, exports, code])
}

/// Builds a WASI module whose `_start` spins forever in an infinite loop.
fn infinite_loop_wasm() -> Vec<u8> {
    let types = section(1, &[1, 0x60, 0, 0]);
    let functions = section(3, &[1, 0]);
    let memory = section(5, &[1, 0x00, 1]);

    let mut exports_body = vec![2];
    exports_body.extend_from_slice(&name("memory"));
    exports_body.extend_from_slice(&[0x02, 0]);
    exports_body.extend_from_slice(&name("_start"));
    exports_body.extend_from_slice(&[0x00, 0]);
    let exports = section(7, &exports_body);

    let body = vec![0, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x0b];
    let mut code_body = vec![1];
    code_body.extend_from_slice(&unsigned(body.len() as u64));
    code_body.extend_from_slice(&body);
    let code = section(10, &code_body);
    module(&[types, functions, memory, exports, code])
}

fn encode_header(digest: [u8; 32], env: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"SMH1");
    out.extend_from_slice(&digest);
    out.extend_from_slice(&u32::try_from(env.len()).unwrap().to_le_bytes());
    for (key, value) in env {
        let entry = format!("{key}={value}");
        out.extend_from_slice(&u32::try_from(entry.len()).unwrap().to_le_bytes());
        out.extend_from_slice(entry.as_bytes());
    }
    out
}

fn open_macro_host_and_exchange(host: WasmtimeMacroHost, write_payload: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut files = Files::new();
    files.place_device(0, MACRO_HOST_PATH, Box::new(host));
    let mut wasi = Wasi::new(files, Box::new(io::empty()), Box::new(io::sink()), Box::new(io::sink()));
    wasi.preopen("/", 0);

    let mut memory = vec![0_u8; 64 * 1024];
    let path_bytes = MACRO_HOST_PATH.as_bytes();
    memory[100..100 + path_bytes.len()].copy_from_slice(path_bytes);
    calls::path_open(
        &mut SliceMemory::new(&mut memory),
        &mut wasi,
        3,
        0,
        100,
        u32::try_from(path_bytes.len()).unwrap(),
        0,
        0,
        0,
        0,
        200,
    )
    .unwrap();
    let fd = u32::from_le_bytes([memory[200], memory[201], memory[202], memory[203]]);

    let data_offset = 1024_usize;
    memory[data_offset..data_offset + write_payload.len()].copy_from_slice(write_payload);
    memory[300..304].copy_from_slice(&u32::try_from(data_offset).unwrap().to_le_bytes());
    memory[304..308].copy_from_slice(&u32::try_from(write_payload.len()).unwrap().to_le_bytes());
    calls::fd_write(&mut SliceMemory::new(&mut memory), &mut wasi, fd, 300, 1, 308).unwrap();
    let written = u32::from_le_bytes([memory[308], memory[309], memory[310], memory[311]]) as usize;
    assert_eq!(written, write_payload.len());

    let mut raw = Vec::new();
    let read_offset = 4096_usize;
    let read_cap = 4096_u32;
    loop {
        memory[320..324].copy_from_slice(&u32::try_from(read_offset).unwrap().to_le_bytes());
        memory[324..328].copy_from_slice(&read_cap.to_le_bytes());
        calls::fd_read(&mut SliceMemory::new(&mut memory), &mut wasi, fd, 320, 1, 328).unwrap();
        let read_bytes = u32::from_le_bytes([memory[328], memory[329], memory[330], memory[331]]) as usize;
        if read_bytes == 0 {
            break;
        }
        raw.extend_from_slice(&memory[read_offset..read_offset + read_bytes]);
    }
    calls::fd_close(&mut SliceMemory::new(&mut memory), &mut wasi, fd).unwrap();

    let mut chunks = Vec::new();
    let mut cursor = 0_usize;
    while cursor < raw.len() {
        let tag = raw[cursor];
        let len = u32::from_le_bytes([raw[cursor + 1], raw[cursor + 2], raw[cursor + 3], raw[cursor + 4]]) as usize;
        cursor += 5;
        chunks.push((tag, raw[cursor..cursor + len].to_vec()));
        cursor += len;
    }
    chunks
}

#[test]
fn macro_host_streams_stdin_stdout_and_env() {
    let engine = Engine::default();
    let module = Module::new(&engine, echo_and_check_env_wasm(1)).unwrap();
    let expected_digest = [0x11_u8; 32];

    let host = WasmtimeMacroHost::new(MacroHostConfig {
        engine,
        load_module: Box::new(move |digest| {
            if digest == expected_digest {
                Ok(module.clone())
            } else {
                Err("unexpected digest".to_owned())
            }
        }),
        memory_limit_bytes: Some(4 << 20),
        fuel_limit: None,
        thread_stack_bytes: None,
        stderr_factory: None,
    })
    .unwrap();

    let mut payload = encode_header(expected_digest, &[("MACRO_KEY", "macro_val")]);
    payload.extend_from_slice(b"PING");

    let chunks = open_macro_host_and_exchange(host, &payload);
    assert_eq!(chunks, vec![(CHUNK_STDOUT, b"PING".to_vec()), (CHUNK_EXITED_OK, Vec::new())]);
}

#[test]
fn macro_host_enforces_memory_limit_bytes() {
    let engine = Engine::default();
    let big_initial = Module::new(&engine, initial_memory_wasm(16)).unwrap();
    let grow_refused = Module::new(&engine, assert_grow_refused_wasm(16)).unwrap();
    let digest_big = [0x22_u8; 32];
    let digest_grow = [0x33_u8; 32];

    let host = WasmtimeMacroHost::new(MacroHostConfig {
        engine,
        load_module: Box::new(move |digest| {
            if digest == digest_big {
                Ok(big_initial.clone())
            } else if digest == digest_grow {
                Ok(grow_refused.clone())
            } else {
                Err("unknown module".to_owned())
            }
        }),
        memory_limit_bytes: Some(128 * 1024),
        fuel_limit: None,
        thread_stack_bytes: None,
        stderr_factory: None,
    })
    .unwrap();

    let big_chunks = open_macro_host_and_exchange(host.clone(), &encode_header(digest_big, &[]));
    assert_eq!(big_chunks.len(), 1);
    assert_eq!(big_chunks[0].0, CHUNK_FAULT);
    let fault_text = String::from_utf8_lossy(&big_chunks[0].1);
    assert!(fault_text.contains("memory"), "expected memory limit fault, got: {fault_text}");

    let grow_chunks = open_macro_host_and_exchange(host, &encode_header(digest_grow, &[]));
    assert_eq!(grow_chunks, vec![(CHUNK_EXITED_OK, Vec::new())]);
}

#[test]
fn macro_host_enforces_fuel_limit() {
    let mut config = Config::new();
    config.consume_fuel(true);
    let engine = Engine::new(&config).unwrap();
    let spinner = Module::new(&engine, infinite_loop_wasm()).unwrap();
    let digest = [0x44_u8; 32];

    let host = WasmtimeMacroHost::new(MacroHostConfig {
        engine,
        load_module: Box::new(move |requested| {
            if requested == digest {
                Ok(spinner.clone())
            } else {
                Err("unknown module".to_owned())
            }
        }),
        memory_limit_bytes: Some(4 << 20),
        fuel_limit: Some(10_000),
        thread_stack_bytes: None,
        stderr_factory: None,
    })
    .unwrap();

    let chunks = open_macro_host_and_exchange(host, &encode_header(digest, &[]));
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].0, CHUNK_FAULT);
    assert_eq!(String::from_utf8_lossy(&chunks[0].1), expansion::out_of_fuel(10_000));
}

/// A module with a memory, a table of one null function, and the exported `_start` of these instructions.
fn start_wasm(code: &[u8]) -> Vec<u8> {
    let types = section(1, &[1, 0x60, 0, 0]);
    let functions = section(3, &[1, 0]);
    let table = section(4, &[1, 0x70, 0, 1]);
    let memory = section(5, &[1, 0x00, 1]);
    let exports = section(7, &[vec![2], name("memory"), vec![0x02, 0], name("_start"), vec![0x00, 0]].concat());

    let body = [&[0], code, &[0x0b]].concat();
    let code = section(10, &[vec![1], unsigned(body.len() as u64), body].concat());
    module(&[types, functions, table, memory, exports, code])
}

/// Catches a trap told with Wasmtime's prefix or backtrace, or in other words than the interpreter's: the diagnostic,
/// and so the result of the same input, would depend on which of the two ran the macro. The test `ends` of
/// `programs/macro/interp/src/instance.rs` has the same programs and texts for the interpreter.
#[test]
fn a_trap_is_told_as_the_interpreter_tells_it() {
    let cases: [(&[u8], &str); 6] = [
        (&[0x00], "wasm `unreachable` instruction executed"),
        (&[0x41, 1, 0x41, 0, 0x6d, 0x1a], "integer divide by zero"),
        (&[0x41, 0x7f, 0x28, 2, 0, 0x1a], "out of bounds memory access"),
        (&[0x41, 7, 0x11, 0, 0], "undefined element: out of bounds table access"),
        (&[0x41, 0, 0x11, 0, 0], "uninitialized element"),
        (&[0x10, 0], "call stack exhausted"),
    ];
    for (code, text) in cases {
        let engine = Engine::default();
        let trapping = Module::new(&engine, start_wasm(code)).unwrap();
        let host = WasmtimeMacroHost::new(MacroHostConfig {
            engine,
            load_module: Box::new(move |_| Ok(trapping.clone())),
            memory_limit_bytes: None,
            fuel_limit: None,
            thread_stack_bytes: None,
            stderr_factory: None,
        })
        .unwrap();

        let chunks = open_macro_host_and_exchange(host, &encode_header([0x55; 32], &[]));
        assert_eq!(chunks, vec![(CHUNK_FAULT, text.as_bytes().to_vec())]);
    }
}
