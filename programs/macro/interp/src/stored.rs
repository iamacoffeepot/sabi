//! Reads a proc macro `Module` artifact from the active store or run contract.

use sabi_digest::Digest;

#[cfg(not(target_arch = "wasm32"))]
pub fn module(program: Digest) -> Result<Vec<u8>, String> {
    use sabi_contracts::{Module, Ref};
    use sabi_store::Store;

    let module: Module = Store::from_environment()
        .get_kind(Ref::new(program))
        .map_err(|error| error.to_string())?;
    Ok(module.0)
}

#[cfg(target_arch = "wasm32")]
pub fn module(program: Digest) -> Result<Vec<u8>, String> {
    use sabi_contracts::{Module, Ref};

    let module: Module = sabi_program::Run::contract()
        .read(Ref::new(program))
        .map_err(|error| error.to_string())?;
    Ok(module.0)
}
