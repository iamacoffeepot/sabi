//! The link program: objects and library objects in, one WASM module out.
//!
//! It follows `contracts/README.md`: the root input `LinkInput` is at `/in/input`, every artifact
//! it refers to is under `/store`, and the root result `LinkResult` goes to `/out/result` with the
//! module and the diagnostics staged beside it. A link error is a result. Exit status is non-zero
//! only for a fault: an input that does not decode, an artifact that is not there, or a module
//! from the linker that is not valid (`rp-link-module-check`), which is never handed on.
//!
//! The linking itself is the pinned Wild linker, called as a library. What this crate adds is the
//! part of rustc that decides *what to ask the linker for* (the `rp-link-arguments` crate), and the adapter that
//! lets the linker read artifacts instead of files (`files`, `archive`). The module the linker writes then has its
//! identical functions folded and its numbers written at their shortest (`rp-link-fold`), as the link's own settings
//! among the crate's options say (`settings`).

mod archive;
mod diagnostics;
mod fault;
mod files;
mod link;
mod lint;
mod run;
mod settings;

use std::process::ExitCode;

fn main() -> ExitCode {
    match run::run(&wasm_rustc_program::Run::contract()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(fault) => {
            eprintln!("link: fault: {fault}");
            ExitCode::FAILURE
        }
    }
}
