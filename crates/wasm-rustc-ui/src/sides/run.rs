//! A built test run with `wasm-rustc-run exec`, the runner's own engine settings: compiled test programs run nowhere
//! else.

use std::fs;
use std::path::Path;
use std::process::Command;

use super::{Ended, MODULE_NAME, Setup, run};

/// What a module did when it was run.
pub struct Ran {
    /// `exit-<status>`, `timeout` or `signal`.
    pub ended: String,
    pub standard_output: Vec<u8>,
    pub standard_error: Vec<u8>,
}

/// Runs a module with `wasm-rustc-run exec`, from the directory it is in, with the test's `run-flags` as its
/// arguments, only its `exec-env` variables and no file system. A trap keeps what the module wrote, adds the line
/// `wasm-rustc-run: trapped reason=<code>` and exits 134, the same on both sides.
pub fn run_module(
    setup: &Setup,
    module: &Path,
    arguments: &[String],
    environment: &[(String, String)],
) -> Result<Ran, String> {
    let directory = module.parent().ok_or("a module path without a directory")?;
    let standard_output = directory.join("stdout");
    let standard_error = directory.join("stderr");
    let mut command = Command::new(&setup.runner);
    command.current_dir(directory).env_clear().arg("exec");
    for (variable, value) in environment {
        command.arg("--env").arg(format!("{variable}={value}"));
    }
    command.arg(MODULE_NAME).arg("--").args(arguments);
    let (ended, _) = run(&mut command, &standard_output, &standard_error, setup.run_limit)?;
    let ended = match ended {
        Ended::Exited(status) => format!("exit-{status}"),
        Ended::Signalled => "signal".to_string(),
        Ended::TimedOut => "timeout".to_string(),
    };
    Ok(Ran {
        ended,
        standard_output: fs::read(&standard_output).unwrap_or_default(),
        standard_error: fs::read(&standard_error).unwrap_or_default(),
    })
}
