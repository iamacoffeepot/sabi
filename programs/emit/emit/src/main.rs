//! The emit program as a `wasm32-wasip1` command, following the run contract in `contracts/README.md`:
//! it reads `/in/input`, writes each artifact its result refers to under `/out/staged`, and writes `/out/result`.
//! It reads nothing else: no arguments, environment or clock.
//!
//! Exit status 0 means a result was written, and a unit emit refuses is such a result. A non-zero status is a
//! fault: the input could not be read or is not a `UnitIr`, or an output could not be written.
//!
//! A function compiled without an optional pass (`guard.rs`) is one line on standard error, which is no part of
//! the result.

use std::process::ExitCode;

#[cfg(target_arch = "wasm32")]
#[global_allocator]
static ALLOCATOR: sabi_emit::alloc::WasmSlabAlloc = sabi_emit::alloc::WasmSlabAlloc::new();

const INPUT_PATH: &str = "/in/input";
const RESULT_PATH: &str = "/out/result";
const STAGED_DIRECTORY: &str = "/out/staged";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("emit: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let input = std::fs::read(INPUT_PATH).map_err(|error| format!("cannot read {INPUT_PATH}: {error}"))?;
    let output = sabi_emit::run(&input).map_err(|error| format!("input: {error}"))?;

    for fallback in &output.fallbacks {
        eprintln!("emit: note: {fallback}");
    }
    for staged in &output.staged {
        let path = format!("{STAGED_DIRECTORY}/{}", staged.name);
        std::fs::write(&path, &staged.framed).map_err(|error| format!("cannot write {path}: {error}"))?;
    }
    std::fs::write(RESULT_PATH, &output.result).map_err(|error| format!("cannot write {RESULT_PATH}: {error}"))
}
