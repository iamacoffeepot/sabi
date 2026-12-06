//! The analyse program: one compilation under the run contract.
//!
//! It takes no arguments and reads no environment. The input is `/in/input` and the artifacts it reaches under
//! `/store`; the result is `/out/result` and `/out/staged`. A compile error is a result. Anything this returns
//! as a failure is a fault of the attempt, and the runner records it as one.

// The crates this links are the compiler's own.
#![feature(rustc_private)]

use std::path::Path;
use std::process::ExitCode;

use wasm_rustc_analyse_driver::program;
use wasm_rustc_program::Run;

/// Where the compiler may write its intermediate files: inside the one directory a program can write to. It is
/// made and removed again within the run, so it is never among the outputs.
const SCRATCH: &str = "/out/scratch";

fn main() -> ExitCode {
    match program::run(&Run::contract(), Path::new(SCRATCH)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(fault) => {
            eprintln!("analyse: {fault}");
            ExitCode::FAILURE
        }
    }
}
