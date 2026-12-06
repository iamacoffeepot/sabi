//! Definition of `rp_proc_macro_clients` for `analyse.wasm`, backed by the in-process `wasmi` interpreter.

#![feature(proc_macro_internals)]

use std::path::Path;

use rustc_proc_macro::bridge::client::Client as ProcMacroClient;
use rustc_span::def_id::StableCrateId;
use wasm_rustc_macro_abi::mirror;
use wasm_rustc_macro_interp::loader;

#[unsafe(no_mangle)]
pub fn rp_proc_macro_clients(
    path: &Path,
    _stable_crate_id: StableCrateId,
    macro_count: usize,
) -> Result<&'static [ProcMacroClient], String> {
    let functions = loader::load_beside(path, macro_count)?;

    // SAFETY: `ProcMacroClient` is the bridge `Client` of the pinned rustc source whose layout `mirror` matches.
    Ok(unsafe { mirror::clients_as::<ProcMacroClient>(functions) })
}
