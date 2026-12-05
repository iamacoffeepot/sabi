//! Whether bytes are a WASM module an engine would accept.
//!
//! A linker that joins a call to a function of another type writes bytes that parse and do not
//! validate, and nothing notices until an engine refuses them. The link program runs this on every
//! module it is about to hand on, and the proof runs it on both modules of every case.

use wasmparser::Validator;

/// `None` for a valid module, else what the validator says is wrong and where.
///
/// The proposals allowed are the validator's own defaults at the locked version, which cover what
/// rustc emits for the WASM targets (exception handling with `exnref`, bulk memory, SIMD, threads,
/// tail calls, 64-bit memories). The proposals it leaves off (the legacy exception instructions,
/// stack switching, custom page sizes) make a module invalid here. The set is fixed when the crate
/// is compiled: choosing it at run time is another feature of the validator's crate, which would
/// also change how the linker's own readers are built.
#[must_use]
pub fn why_invalid(module: &[u8]) -> Option<String> {
    Validator::new().validate_all(module).err().map(|error| error.to_string())
}
