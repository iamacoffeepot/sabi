//! Reads a proc macro `Module` artifact from the active store or run contract.

use wasm_rustc_digest::Digest;

#[cfg(not(target_arch = "wasm32"))]
pub fn module(program: Digest) -> Result<Vec<u8>, String> {
    use wasm_rustc_contracts::{Module, Ref};
    use wasm_rustc_store::Store;

    let module: Module = Store::from_environment()
        .get_kind(Ref::new(program))
        .map_err(|error| error.to_string())?;
    Ok(module.0)
}

#[cfg(target_arch = "wasm32")]
pub fn module(program: Digest) -> Result<Vec<u8>, String> {
    use wasm_rustc_contracts::{Module, Ref};

    let module: Module = wasm_rustc_program::Run::contract()
        .read(Ref::new(program))
        .map_err(|error| error.to_string())?;
    Ok(module.0)
}
