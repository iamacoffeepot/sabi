//! Stands in for `rustc_metadata/src/host_dylib.rs` when the compiler is built as a program
//! (`--cfg rp_fills`).
//!
//! A program loads no native code, so nothing here opens a library. A codegen backend is supplied
//! through `make_codegen_backend`, never loaded by path, and asking for one by path reports the
//! error kind the native loader reports, so the diagnostics path is the upstream one. A proc macro
//! crate is reached through the proc macro program: the request goes to `rp_proc_macro_clients`,
//! which the linked program defines.

use std::path::Path;

use rustc_proc_macro::bridge::client::Client as ProcMacroClient;
use rustc_session::StableCrateId;

use crate::locator::CrateError;
use crate::rmeta::CrateRoot;

const NO_NATIVE_CODE: &str = ": a program cannot load native code";
const NOT_THE_CRATE_LOADER: &str = ": a program gives proc macros to the crate loader only";

unsafe extern "Rust" {
    /// The clients of the proc macro crate whose library the crate locator found at `path`, in the
    /// order of the macro list in that crate's metadata. An `Err` is the reason, in the shape of
    /// upstream's loader errors (`: reason`); it is reported as a failure to open `path`.
    ///
    /// Defined once in every linked program, with `#[unsafe(no_mangle)]` and exactly this
    /// signature: by team macro's relay (`programs/macro/relay`), or by `rp-no-macro-relay`
    /// (`programs/analyse/host/no-macro-relay`) for a program that expands no proc macros.
    ///
    /// `macro_count` is the length of that macro list, which the definition cannot read for
    /// itself and needs before it can answer: it returns one client per macro.
    fn rp_proc_macro_clients(
        path: &Path,
        stable_crate_id: StableCrateId,
        macro_count: usize,
    ) -> Result<&'static [ProcMacroClient], String>;
}

pub enum DylibError {
    DlOpen(String, String),
    DlSym(String, String),
}

impl From<DylibError> for CrateError {
    fn from(err: DylibError) -> CrateError {
        match err {
            DylibError::DlOpen(path, err) => CrateError::DlOpen(path, err),
            DylibError::DlSym(path, err) => CrateError::DlSym(path, err),
        }
    }
}

pub unsafe fn load_symbol_from_dylib<T: Copy>(path: &Path, _sym_name: &str) -> Result<T, DylibError> {
    Err(DylibError::DlOpen(path.display().to_string(), NO_NATIVE_CODE.to_string()))
}

/// What the crate loader calls for a proc macro crate in place of upstream's `dlsym_proc_macros`
/// (the patch's hunk in `creader.rs`): `root` is the root of the metadata the macro list is in.
pub(crate) fn proc_macro_clients(path: &Path, root: &CrateRoot) -> Result<&'static [ProcMacroClient], DylibError> {
    // SAFETY: the definition is a Rust function with the declared signature; a program that
    // defines none, or two, does not link.
    unsafe { rp_proc_macro_clients(path, root.stable_crate_id(), root.proc_macro_count()) }
        .map_err(|reason| DylibError::DlOpen(path.display().to_string(), reason))
}

/// Upstream's other caller is `locator::get_proc_macros`, the entry of rust-analyzer's proc macro
/// server, which no program runs. It has no count to give, so it is refused.
pub(crate) fn dlsym_proc_macros(
    path: &Path,
    _stable_crate_id: StableCrateId,
) -> Result<&'static [ProcMacroClient], DylibError> {
    Err(DylibError::DlOpen(path.display().to_string(), NOT_THE_CRATE_LOADER.to_string()))
}
