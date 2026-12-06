//! The analyse program: one compilation under the run contract.
//!
//! It takes no arguments and reads no environment. The input is `/in/input` and the artifacts it reaches under
//! `/store`; the result is `/out/result` and `/out/staged`. A compile error is a result. Anything this returns
//! as a failure is a fault of the attempt, and the runner records it as one.
//!
//! A runner may instead run it in two steps (a library-set snapshot): [`rp_analyse_prepare`] on a world whose
//! `/in/input` is a `LibrarySet`, after which the program has returned and nothing is on its stack, then `__main_void`,
//! the `main` below, on a crate's world, in an instance given the memory the first step left.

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

/// The first step of a run from a library-set snapshot (`program::prepare`). 0 when the set's metadata was read and
/// kept; 1 when not, with the reason on standard error.
#[unsafe(no_mangle)]
pub extern "C" fn rp_analyse_prepare() -> i32 {
    match program::prepare(&Run::contract()) {
        Ok(_) => 0,
        Err(fault) => {
            eprintln!("analyse: {fault}");
            1
        }
    }
}
