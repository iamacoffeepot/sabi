//! Native rustc on a case: `--emit=metadata` for a check, a full build otherwise, the module kept for a run.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::{Built, Ended, MODULE_NAME, Setup, is_diagnostic, lines_of, run};

/// What native rustc did with a case.
pub struct Native {
    /// `pass`, `fail`, `ice` (exit status 101, which is how rustc ends after an internal compiler error),
    /// `timeout`, or `exit-<status>`.
    pub outcome: String,
    /// The diagnostic lines of standard error: one JSON object each.
    pub diagnostics: Vec<String>,
    /// The other lines of standard error, which a result carries as its standard error text.
    pub text: Vec<String>,
    /// Every line of standard error in the order written.
    pub lines: Vec<String>,
    pub took: Duration,
    /// What native rustc wrote to standard output (`-Z unpretty`, `-Z` dumps): not a diagnostic.
    pub standard_output: Vec<u8>,
    /// Whether a line named a library source file by its path on the host, which was replaced.
    pub host_path_replaced: bool,
    /// For `NativeMode::Run`, the module native rustc linked: `<case directory>/run-native/module.wasm`.
    pub module: Option<PathBuf>,
}

impl Native {
    pub fn accepted(&self) -> bool {
        self.outcome == "pass"
    }
}

/// How far native rustc is asked to go.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NativeMode {
    /// `--emit=metadata`: what upstream's test tool asks for a test it checks and does not build.
    Check,
    /// The default: a full build, which also reports what only code generation finds.
    Build,
    /// A full build whose module is kept, to be run.
    Run,
}
/// `built` is where the case's auxiliaries are, when it has any.
#[allow(clippy::too_many_arguments)] // the case's parts, each used once
pub fn native(
    setup: &Setup,
    mode: NativeMode,
    tree: &Path,
    root: &str,
    flags: &[String],
    environment: &[(String, String)],
    built: &Built,
    case_directory: &Path,
) -> Result<Native, String> {
    let output_directory = case_directory.join("native-out");
    fs::create_dir_all(&output_directory).map_err(|error| format!("{}: {error}", output_directory.display()))?;
    let (emit, name): (&[&str], &str) = match mode {
        NativeMode::Check => (&["--emit=metadata"], "native"),
        NativeMode::Build => (&[], "native-build"),
        NativeMode::Run => (&[], "native"),
    };
    let standard_output = case_directory.join(format!("{name}.stdout"));
    let standard_error = case_directory.join(format!("{name}.jsonl"));
    let (ended, took) = run(
        Command::new(&setup.rustc)
            .current_dir(tree)
            .env_clear()
            .env("RUSTC_BOOTSTRAP", "1")
            // As upstream's test tool sets it (`compiletest/src/directives.rs`, `rustc_env`): an internal compiler
            // error writes no report file and prints no line naming one, a path the programs' result cannot have.
            .env("RUSTC_ICE", "0")
            .envs(environment.iter().map(|(name, value)| (name, value)))
            .args(flags)
            .args(&built.native_arguments)
            .arg("--error-format=json")
            .args(emit)
            .arg("--out-dir")
            .arg(&output_directory)
            .arg(root),
        &standard_output,
        &standard_error,
        setup.native_limit,
    )?;
    let module = match mode {
        NativeMode::Run => keep_module(&output_directory, &case_directory.join("run-native"))?,
        NativeMode::Check | NativeMode::Build => None,
    };
    let _ = fs::remove_dir_all(&output_directory);
    let as_printed = lines_of(&standard_error);
    let lines: Vec<String> = as_printed
        .iter()
        .map(|line| line.replace(&setup.library_source_on_host, &setup.library_source_recorded))
        .collect();
    let host_path_replaced_in_errors = lines != as_printed;
    let (diagnostics, text) = lines.iter().cloned().partition(|line| is_diagnostic(line));
    // The exit status says whether rustc panicked. A message is no sign of it: the error for a query cycle
    // found while printing a cycle begins `internal compiler error:` and rustc then exits 1 as for any error.
    let outcome = match ended {
        Ended::TimedOut => "timeout".to_string(),
        Ended::Signalled => "signal".to_string(),
        Ended::Exited(101) => "ice".to_string(),
        Ended::Exited(0) => "pass".to_string(),
        Ended::Exited(1) => "fail".to_string(),
        Ended::Exited(status) => format!("exit-{status}"),
    };
    // What rustc prints may name a library file too (`-Z unpretty=thir-tree` prints every span); the same
    // prefix is replaced there, in text that is UTF-8.
    let printed = fs::read(&standard_output).unwrap_or_default();
    let standard_output = match String::from_utf8(printed.clone()) {
        Ok(text) => text.replace(&setup.library_source_on_host, &setup.library_source_recorded).into_bytes(),
        Err(error) => error.into_bytes(),
    };
    let host_path_replaced = host_path_replaced_in_errors || printed != standard_output;
    Ok(Native { outcome, diagnostics, text, lines, took, standard_output, host_path_replaced, module })
}

/// Moves the one `.wasm` file native rustc wrote into `to` under the name both sides run, if there is one.
fn keep_module(output_directory: &Path, to: &Path) -> Result<Option<PathBuf>, String> {
    let entries = fs::read_dir(output_directory).map_err(|error| format!("{}: {error}", output_directory.display()))?;
    let written = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|extension| extension == "wasm"));
    let Some(written) = written else {
        return Ok(None);
    };
    fs::create_dir_all(to).map_err(|error| format!("{}: {error}", to.display()))?;
    let kept = to.join(MODULE_NAME);
    fs::rename(&written, &kept).map_err(|error| format!("{}: {error}", written.display()))?;
    Ok(Some(kept))
}
