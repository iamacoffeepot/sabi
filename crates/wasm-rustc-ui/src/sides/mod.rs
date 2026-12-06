//! The two sides of a comparison: native rustc, and the programs through `wasm-rustc-pipe`.
//!
//! Both get the same source tree (the test file under its own name, or its whole directory when it reads
//! other files) and the same flags. Native rustc runs with its own sysroot, library source included, as a
//! user's does; the library set the programs get carries the same source. In the front end both sides are
//! also told `--emit=metadata` after the case's flags, which is how upstream's test tool checks a test it does not
//! build, and the programs stop after analyse (`--stop-after analyse`): analyse lowers nothing unless the case's
//! own `--emit` asks for code, as native rustc then builds it.
//!
//! - `native.rs`: native rustc on a case.
//! - `programs.rs`: `wasm-rustc-pipe compile` on a case.
//! - `auxiliary.rs`: a case's auxiliary crates on both sides, proc macros through `tools/pipeline-macro-program.sh`.
//! - `run.rs`: a built module run with `wasm-rustc-run exec`.

mod auxiliary;
mod native;
mod programs;
mod run;

pub use auxiliary::{AuxiliaryFailed, auxiliaries};
pub use native::{NativeMode, native};
pub use programs::{PipelineMode, pipeline};
pub use run::run_module;

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::host_paths::HostPaths;
use crate::outside::Layout;

/// Where the tools and inputs of a run are.
pub struct Setup {
    /// The `rustc` binary of the version under test (not the rustup proxy).
    pub rustc: PathBuf,
    /// Where the toolchain keeps the standard library's source on this host
    /// (`<sysroot>/lib/rustlib/src/rust`). Native rustc names a library file in a diagnostic by this path.
    pub library_source_on_host: String,
    /// The path the library metadata records for the same directory (`/rustc/<commit>`), which is how the
    /// programs name such a file. The host's path is replaced by it in native rustc's lines before the
    /// comparison: the one thing that is rewritten, and each case it happens in is marked.
    pub library_source_recorded: String,
    /// `wasm-rustc-pipe`.
    pub pipe: PathBuf,
    /// `wasm-rustc-run`: `exec` runs a built test, `admit` puts a macro program into the store.
    pub runner: PathBuf,
    /// The store the programs run in (`WASM_RUSTC_STORE`).
    pub store: PathBuf,
    /// The digest of the analyse module, from the programs file.
    pub analyse_module: String,
    /// The programs file `wasm-rustc-pipe --programs` reads.
    pub programs: PathBuf,
    pub native_limit: Duration,
    /// The most a run of the programs may take, whatever native rustc took.
    pub pipeline_limit: Duration,
    /// A run of the programs is stopped after `pipeline_floor` plus `pipeline_factor` times what native
    /// rustc took on the same case, or after `pipeline_limit` when that is sooner.
    pub pipeline_floor: Duration,
    pub pipeline_factor: u32,
    /// Further arguments of `wasm-rustc-pipe compile` in the run slice: what every link of the target takes
    /// (`--start-object <crt1-command.o> --archive c=<libc.a> --native-library c=<libc.a>`).
    pub link_arguments: Vec<String>,
    /// The library set every crate of the run is compiled against, when it is not the programs file's own
    /// (`--libraries` of `wasm-rustc-pipe`): the run slice's `wasm32-wasip1` set.
    pub libraries: Option<String>,
    /// `tests/auxiliary/minicore.rs` of the version under test, for a test with `add-minicore`.
    pub minicore: PathBuf,
    /// The most a built test may run.
    pub run_limit: Duration,
    /// `tools/pipeline-macro-program.sh`, which makes a proc macro auxiliary's program and metadata. Without it a
    /// case with a proc macro auxiliary is not compared.
    pub macro_program: PathBuf,
    /// The host's workspace root, native sysroot and upstream directory, which a result line names by placeholders.
    pub host_paths: HostPaths,
}

impl Setup {
    /// How long the programs get for a case native rustc decided in `native_took`.
    pub fn limit_after(&self, native_took: Duration) -> Duration {
        (self.pipeline_floor + native_took * self.pipeline_factor).min(self.pipeline_limit)
    }
}

/// How a command ended.
pub enum Ended {
    Exited(i32),
    Signalled,
    TimedOut,
}

impl Ended {
    /// The word a result line gives for it.
    pub fn word(&self) -> String {
        match self {
            Self::Exited(status) => format!("exit-{status}"),
            Self::Signalled => "signal".to_string(),
            Self::TimedOut => "timeout".to_string(),
        }
    }
}

/// Runs a command with its output in two files, and stops it when it runs past `limit`.
pub fn run(
    command: &mut Command,
    standard_output: &Path,
    standard_error: &Path,
    limit: Duration,
) -> Result<(Ended, Duration), String> {
    let open = |path: &Path| File::create(path).map_err(|error| format!("{}: {error}", path.display()));
    let mut child = command
        .stdin(Stdio::null())
        .stdout(open(standard_output)?)
        .stderr(open(standard_error)?)
        .spawn()
        .map_err(|error| format!("cannot start {command:?}: {error}"))?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            let ended = status.code().map_or(Ended::Signalled, Ended::Exited);
            return Ok((ended, started.elapsed()));
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Ok((Ended::TimedOut, started.elapsed()));
        }
        thread::sleep(Duration::from_millis(15));
    }
}

pub fn lines_of(path: &Path) -> Vec<String> {
    let bytes = fs::read(path).unwrap_or_default();
    String::from_utf8_lossy(&bytes).lines().map(str::to_string).collect()
}

fn is_expected_output(name: &str) -> bool {
    [".stderr", ".stdout", ".fixed", ".svg"].iter().any(|suffix| name.ends_with(suffix))
}

/// A test that reads its directory gets all of it as its source tree. A directory larger than this is
/// not copied once per test; the case is then a skip that says so.
const MOST_FILES_IN_A_TREE: usize = 3000;

/// Copies a directory's files, without the expected-output files of upstream's test tool.
pub fn copy_directory(from: &Path, to: &Path) -> Result<(), String> {
    let mut pending = vec![(from.to_path_buf(), to.to_path_buf())];
    let mut copied = 0;
    while let Some((source, target)) = pending.pop() {
        fs::create_dir_all(&target).map_err(|error| format!("{}: {error}", target.display()))?;
        let entries = fs::read_dir(&source).map_err(|error| format!("{}: {error}", source.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let name = entry.file_name();
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            if kind.is_dir() {
                pending.push((entry.path(), target.join(&name)));
            } else if !is_expected_output(&name.to_string_lossy()) {
                copied += 1;
                if copied > MOST_FILES_IN_A_TREE {
                    return Err(format!("{} holds more than {MOST_FILES_IN_A_TREE} files", from.display()));
                }
                fs::copy(entry.path(), target.join(&name))
                    .map_err(|error| format!("{}: {error}", entry.path().display()))?;
            }
        }
    }
    Ok(())
}

/// Makes the source tree of a case in `<case directory>/tree` and returns it. The test (or its whole
/// directory) goes under `layout.prefix`, and each file it names outside its directory at its own place.
pub fn source_tree(
    test_file: &Path,
    case_directory: &Path,
    whole_directory: bool,
    layout: &Layout,
) -> Result<PathBuf, String> {
    let tree = case_directory.join("tree");
    let _ = fs::remove_dir_all(case_directory);
    let place = tree.join(&layout.prefix);
    fs::create_dir_all(&place).map_err(|error| format!("{}: {error}", place.display()))?;
    let file_name = test_file.file_name().ok_or("a test path without a file name")?;
    if whole_directory {
        let directory = test_file.parent().ok_or("a test path without a directory")?;
        copy_directory(directory, &place)?;
    } else {
        fs::copy(test_file, place.join(file_name)).map_err(|error| format!("{}: {error}", test_file.display()))?;
    }

    for (host, in_tree) in &layout.files {
        let target = tree.join(in_tree);
        let parent = target.parent().ok_or("a named file without a directory")?;
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        fs::copy(host, &target).map_err(|error| format!("{}: {error}", host.display()))?;
    }
    Ok(tree)
}

/// Whether a line of rustc's standard error under `--error-format=json` is a diagnostic.
pub fn is_diagnostic(line: &str) -> bool {
    line.starts_with("{\"$message_type\"")
}

/// The name both sides' modules are run under, each in a directory of its own, so that a message of the
/// engine that names the module is the same text on both sides.
pub const MODULE_NAME: &str = "module.wasm";

/// What each side gives a test after its auxiliaries are built: native rustc the directory they are in
/// (`-L`) and an `--extern NAME=<file>` for each the test names; `wasm-rustc-pipe` the library set they joined and an
/// `--extern NAME` for each.
pub struct Built {
    pub native_arguments: Vec<String>,
    pub pipeline_arguments: Vec<String>,
}

impl Built {
    /// A case without auxiliaries: the run's own library set, nothing else.
    pub fn nothing(setup: &Setup) -> Self {
        let pipeline_arguments =
            setup.libraries.as_ref().map_or_else(Vec::new, |digest| vec!["--libraries".to_string(), digest.clone()]);
        Self { native_arguments: Vec::new(), pipeline_arguments }
    }
}
