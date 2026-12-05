//! Subprocess helpers for `xtask`.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Resolves the repository root from `xtask`'s `CARGO_MANIFEST_DIR`.
pub fn workspace_root() -> Result<PathBuf, String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("cannot determine workspace root from {}", manifest_dir.display()))
}

/// Runs `cargo <args>` in `cwd`, inheriting stdout and stderr.
pub fn run_cargo(cwd: &Path, args: &[&str]) -> Result<(), String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(&cargo)
        .current_dir(cwd)
        .args(args)
        .status()
        .map_err(|error| format!("failed to run cargo {}: {error}", args.join(" ")))?;

    if status.success() {
        return Ok(());
    }

    Err(format!("cargo {} exited with status {status}", args.join(" ")))
}

/// Checks whether a cargo subcommand (such as `nextest`) is installed.
pub fn cargo_subcommand_available(cwd: &Path, subcommand: &str) -> bool {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    Command::new(cargo)
        .current_dir(cwd)
        .args([subcommand, "--version"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
