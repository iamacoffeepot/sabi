//! Loads a proc macro program from its digest sidecar (`<library>.macro-program`) into the `wasmi` host.

use std::ffi::OsString;
use std::fmt::Display;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sabi_digest::Digest;
use sabi_macro_abi::mirror::RunClient;
use sabi_macro_relay::slots;

use crate::host_device::{self, HostDeviceProgram};
use crate::session::InterpretedProgram;
use crate::stored;

/// Appended to the library's file path to locate its stored macro program digest.
pub const PROGRAM_NAME_SUFFIX: &str = ".macro-program";

/// Path of the digest file sitting beside a staged proc macro library.
#[must_use]
pub fn program_named_beside(library: &Path) -> PathBuf {
    let mut name = OsString::from(library);
    name.push(PROGRAM_NAME_SUFFIX);
    PathBuf::from(name)
}

/// Loads `macro_count` client entrypoints for the proc macro library at `library`.
pub fn load_beside(library: &Path, macro_count: usize) -> Result<&'static [RunClient], String> {
    let named = program_named_beside(library);
    let refused = |reason: &dyn Display| format!(": the name of its macro program, {}: {reason}", named.display());

    let text = fs::read_to_string(&named).map_err(|error| refused(&error))?;
    let program = Digest::from_hex(text.trim()).ok_or_else(|| refused(&"is not a digest"))?;

    load(program, macro_count).map_err(|reason| format!(": its macro program {program}: {reason}"))
}

/// Loads `macro_count` client entrypoints for the stored macro `Module` at `program`.
pub fn load(program: Digest, macro_count: usize) -> Result<&'static [RunClient], String> {
    let macro_count = u32::try_from(macro_count).map_err(|error| error.to_string())?;
    if host_device::is_available() {
        return slots::clients_for(Arc::new(HostDeviceProgram::new(program)), macro_count)
            .map_err(|full| full.to_string());
    }

    let module = stored::module(program)?;
    let interpreted = InterpretedProgram::new(&module)?;
    slots::clients_for(Arc::new(interpreted), macro_count).map_err(|full| full.to_string())
}
