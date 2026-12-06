//! The programs on a case, through `wasm-rustc-pipe compile`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::{Built, Ended, MODULE_NAME, Setup, lines_of, run};

/// What the programs did with a case.
pub struct Pipeline {
    /// `pass` (analyse accepted the crate, or printed what an option asked for and stopped), `fail` (analyse
    /// refused it), `fault-<program>-<reason>`, `refused` (`wasm-rustc-pipe` would not take the command line),
    /// `timeout`, or `exit-<status>`.
    pub outcome: String,
    /// What analyse said, one JSON object per line.
    pub diagnostics: Vec<String>,
    /// The result's standard error text: what rustc wrote there that is not a diagnostic.
    pub text: Vec<String>,
    /// The result's standard output.
    pub standard_output: Vec<u8>,
    /// The word `wasm-rustc-pipe` ended the crate with: `analysed`, `stopped`, `linked`, `packed`, `emitted`,
    /// `emit-refused`, `link-failed`; empty for a refused crate or a fault.
    pub back_end: String,
    /// The linked module, when the crate was linked and the mode asked for it.
    pub module: Option<PathBuf>,
    pub took: Duration,
    /// The last line `wasm-rustc-pipe` wrote to standard error, for a refusal or a fault.
    pub complaint: String,
    /// What the analyse program wrote to its own standard error, which is not part of its result.
    pub program_standard_error: Vec<String>,
    /// What it wrote to its own standard output, which is not part of its result either.
    pub program_standard_output: Vec<u8>,
}

impl Pipeline {
    pub fn accepted(&self) -> bool {
        self.outcome == "pass"
    }
}

/// How far the programs are asked to go.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PipelineMode {
    /// A check: `--stop-after analyse`, and `--emit=metadata` after the case's flags, as native rustc is asked.
    /// Analyse lowers nothing unless the case's own `--emit` asks for code.
    Check,
    /// `--stop-after analyse` with the case's flags alone: what the run slice reads analyse's diagnostics from
    /// after a failed link, the same analyse run as the build's.
    Analyse,
    /// The whole graph, with the linked module written to `<case directory>/run-ours/module.wasm`.
    Link,
}

#[allow(clippy::too_many_arguments)] // the case's parts, each used once
pub fn pipeline(
    setup: &Setup,
    mode: PipelineMode,
    limit: Duration,
    tree: &Path,
    root: &str,
    flags: &[String],
    environment: &[(String, String)],
    built: &Built,
    case_directory: &Path,
) -> Result<Pipeline, String> {
    let standard_output = case_directory.join("pipe.out");
    let standard_error = case_directory.join("pipe.err");
    let diagnostics_file = case_directory.join("ours.jsonl");
    let result_output = case_directory.join("ours.stdout");
    let result_text = case_directory.join("ours.stderr-text");
    let mut command = Command::new(&setup.pipe);
    command
        .env("WASM_RUSTC_STORE", &setup.store)
        .arg("compile")
        .arg("--programs")
        .arg(&setup.programs)
        .arg("--source")
        .arg(tree)
        .args(["--root", root, "--allow-unstable-features", "--out-diagnostics"])
        .arg(&diagnostics_file)
        .arg("--out-standard-output")
        .arg(&result_output)
        .arg("--out-standard-error")
        .arg(&result_text)
        .args(&setup.link_arguments)
        .args(&built.pipeline_arguments);
    for (name, value) in environment {
        command.arg("--env").arg(format!("{name}={value}"));
    }
    let module = case_directory.join("run-ours").join(MODULE_NAME);
    match mode {
        PipelineMode::Check | PipelineMode::Analyse => {
            command.args(["--stop-after", "analyse"]);
        }
        PipelineMode::Link => {
            let directory = case_directory.join("run-ours");
            fs::create_dir_all(&directory).map_err(|error| format!("{}: {error}", directory.display()))?;
            command.arg("--out-module").arg(&module);
        }
    }
    command.arg("--").args(flags);
    if mode == PipelineMode::Check {
        command.arg("--emit=metadata");
    }
    let (ended, took) = run(&mut command, &standard_output, &standard_error, limit)?;
    let printed = lines_of(&standard_output);
    let last_line = printed.last().cloned().unwrap_or_default();
    let complaint = lines_of(&standard_error).last().cloned().unwrap_or_default();
    let status_word = last_line.split_whitespace().next().unwrap_or("");
    let field = |name: &str| {
        last_line.split_whitespace().find_map(|word| word.strip_prefix(name)).unwrap_or("unknown").to_string()
    };
    let (outcome, back_end) = match (ended, status_word) {
        (Ended::TimedOut, _) => ("timeout".to_string(), String::new()),
        (Ended::Signalled, _) => ("signal".to_string(), String::new()),
        (Ended::Exited(0), "analyse-failed" | "pack-failed") => ("fail".to_string(), String::new()),
        (
            Ended::Exited(0),
            "analysed" | "stopped" | "linked" | "packed" | "emitted" | "emit-refused" | "link-failed",
        ) => ("pass".to_string(), status_word.to_string()),
        (Ended::Exited(3), "FAULT") => (format!("fault-{}-{}", field("program="), field("reason=")), String::new()),
        (Ended::Exited(2), _) => ("refused".to_string(), String::new()),
        (Ended::Exited(status), _) => (format!("exit-{status}"), String::new()),
    };
    // The run's input is named on its `ran` line, or on the `FAULT` line when the run left no result.
    let names_the_run =
        |line: &&String| line.starts_with("ran program=analyse ") || line.starts_with("FAULT program=analyse ");
    let analyse_run = printed.iter().find(names_the_run).cloned().unwrap_or_default();
    let run_field =
        |name: &str| analyse_run.split_whitespace().find_map(|word| word.strip_prefix(name)).map(str::to_string);
    let (program_standard_error, program_standard_output) = run_field("input=").map_or_else(
        || (Vec::new(), Vec::new()),
        |input| {
            let kept = setup.store.join(".output");
            let name = format!("{}-{input}", setup.analyse_module);
            let printed = fs::read(kept.join(format!("{name}.stdout"))).unwrap_or_default();
            (lines_of(&kept.join(format!("{name}.stderr"))), printed)
        },
    );
    // After a failed link the file `wasm-rustc-pipe` wrote also holds link's diagnostics and a summary composed of
    // both programs' counts. What the compiler said about the crate is analyse's own, which a second call
    // that stops after analyse gives from the remembered run, in a directory beside this one.
    let diagnostics = if mode == PipelineMode::Link && back_end == "link-failed" {
        let beside = case_directory.join("analyse-alone");
        fs::create_dir_all(&beside).map_err(|error| format!("{}: {error}", beside.display()))?;
        pipeline(setup, PipelineMode::Analyse, limit, tree, root, flags, environment, built, &beside)?.diagnostics
    } else {
        lines_of(&diagnostics_file)
    };
    Ok(Pipeline {
        outcome,
        diagnostics,
        text: lines_of(&result_text),
        standard_output: fs::read(&result_output).unwrap_or_default(),
        module: (back_end == "linked" && module.is_file()).then_some(module),
        back_end,
        took,
        complaint,
        program_standard_error,
        program_standard_output,
    })
}
