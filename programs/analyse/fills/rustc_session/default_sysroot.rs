//! Stands in for `default_sysroot` in `rustc_session/src/filesearch.rs` when the compiler is built
//! as a program (`--cfg rp_fills`).
//!
//! Upstream finds the sysroot from the path of the running `rustc_driver` library or of the
//! executable. A program has neither on a file system: its libraries arrive as input
//! artifacts under a root the run contract fixes. Upstream computes the default even when
//! `--sysroot` is given, so this must answer without failing.

use std::path::PathBuf;

/// Where a program finds its libraries when its options name no sysroot.
const PROGRAM_SYSROOT: &str = "/sysroot";

pub(crate) fn default_sysroot() -> PathBuf {
    PathBuf::from(PROGRAM_SYSROOT)
}
