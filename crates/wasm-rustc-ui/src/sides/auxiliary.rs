//! A case's auxiliary crates, built on both sides before the test.

use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::{Built, Ended, Setup, lines_of, run};
use crate::auxiliary::{Auxiliary, Extern};

/// An auxiliary that one side could not build: the case ends there.
pub struct AuxiliaryFailed {
    /// `native` or `ours`.
    pub side: &'static str,
    pub file: String,
    /// How it ended: an exit status, `timeout`, or the last line `wasm-rustc-pipe` printed.
    pub ended: String,
    /// The first error either side wrote.
    pub says: String,
}

fn first_error(path: &Path) -> String {
    lines_of(path).into_iter().find(|line| line.contains("error")).unwrap_or_default()
}

/// Builds a case's auxiliaries on both sides, in order: natively into `<case directory>/auxiliary-native`,
/// and through `wasm-rustc-pipe`, each compiled against the set the one before it joined. Both build from the
/// case's tree, where the auxiliaries are under `auxiliary/`, so that a path one of them records reads the
/// same on both sides.
#[allow(clippy::too_many_lines, reason = "ported whole from the frozen runner; split when it next changes")]
pub fn auxiliaries(
    setup: &Setup,
    auxiliaries: &[Auxiliary],
    externs: &[Extern],
    tree: &Path,
    case_directory: &Path,
) -> Result<Result<Built, AuxiliaryFailed>, String> {
    let native_directory = case_directory.join("auxiliary-native");
    fs::create_dir_all(&native_directory).map_err(|error| format!("{}: {error}", native_directory.display()))?;
    let proc_macros: Vec<&str> = auxiliaries
        .iter()
        .filter(|auxiliary| auxiliary.proc_macro)
        .map(|auxiliary| auxiliary.crate_name.as_str())
        .collect();
    let library_of = |crate_name: &str| {
        let file = if proc_macros.contains(&crate_name) {
            format!("lib{crate_name}.so")
        } else {
            format!("lib{crate_name}.rlib")
        };
        native_directory.join(file)
    };
    let native_externs = |externs: &[Extern]| -> Vec<String> {
        externs
            .iter()
            .flat_map(|one| ["--extern".to_string(), format!("{}={}", one.name, library_of(&one.crate_name).display())])
            .collect()
    };
    let mut libraries = setup.libraries.clone();
    // `--proc-macro NAME=METADATA,PROGRAM` of each macro library made since the last packed set, which holds
    // the earlier ones (`wasm-rustc-pipe`).
    let mut macro_libraries: Vec<String> = Vec::new();
    for (index, auxiliary) in auxiliaries.iter().enumerate() {
        let root = auxiliary.in_tree.clone();
        let standard_output = case_directory.join(format!("auxiliary-{index}.native.out"));
        let standard_error = case_directory.join(format!("auxiliary-{index}.native.err"));
        // A proc macro crate is built for the host, as upstream's `force_host`; native rustc then loads it.
        let native_flags = if auxiliary.proc_macro {
            for_the_host(&auxiliary.flags)
        } else {
            auxiliary.flags.clone()
        };
        let mut native_command = Command::new(&setup.rustc);
        native_command.current_dir(tree).env_clear().env("RUSTC_BOOTSTRAP", "1").env("RUSTC_ICE", "0");
        // Linking the host's dynamic library takes the system's `cc`, found on the path.
        if let Some(path) = env::var_os("PATH").filter(|_| auxiliary.proc_macro) {
            native_command.env("PATH", path);
        }
        let (ended, _) = run(
            native_command
                .args(&native_flags)
                .args(native_externs(&auxiliary.externs))
                .arg("-L")
                .arg(&native_directory)
                .arg("--out-dir")
                .arg(&native_directory)
                .arg(&root),
            &standard_output,
            &standard_error,
            setup.native_limit,
        )?;
        if !matches!(ended, Ended::Exited(0)) {
            return Ok(Err(AuxiliaryFailed {
                side: "native",
                file: auxiliary.file.clone(),
                ended: ended.word(),
                says: first_error(&standard_error),
            }));
        }

        if auxiliary.proc_macro {
            let made = macro_program(setup, auxiliary, tree, case_directory, index)?;
            match made {
                Ok(word) => macro_libraries.push(word),
                Err(failed) => return Ok(Err(failed)),
            }
            continue;
        }

        let standard_output = case_directory.join(format!("auxiliary-{index}.pipe.out"));
        let standard_error = case_directory.join(format!("auxiliary-{index}.pipe.err"));
        let diagnostics = case_directory.join(format!("auxiliary-{index}.ours.jsonl"));
        let mut command = Command::new(&setup.pipe);
        command
            .env("WASM_RUSTC_STORE", &setup.store)
            .arg("compile")
            .arg("--programs")
            .arg(&setup.programs)
            .arg("--source")
            .arg(tree)
            .args(["--root", &root, "--allow-unstable-features", "--out-diagnostics"])
            .arg(&diagnostics)
            .args(&setup.link_arguments);
        if let Some(digest) = &libraries {
            command.args(["--libraries", digest]);
        }
        for word in &macro_libraries {
            command.arg("--proc-macro").arg(word);
        }
        for one in &auxiliary.externs {
            command.arg("--extern").arg(one.for_the_pipeline());
        }
        let (ended, _) =
            run(command.arg("--").args(&auxiliary.flags), &standard_output, &standard_error, setup.pipeline_limit)?;
        let last_line = lines_of(&standard_output).last().cloned().unwrap_or_default();
        let packed = last_line
            .strip_prefix("packed ")
            .and_then(|rest| rest.split_whitespace().find_map(|word| word.strip_prefix("library-set=")));
        match (ended, packed) {
            (Ended::Exited(0), Some(digest)) => {
                libraries = Some(digest.to_string());
                macro_libraries.clear();
            }
            (ended, _) => {
                let complaint = lines_of(&standard_error).last().cloned().unwrap_or_default();
                let says =
                    lines_of(&diagnostics).into_iter().find(|line| line.contains("\"error\"")).unwrap_or(complaint);
                // A run stopped by the time limit has printed its `input` line and no more: it says `timeout`.
                let stopped = matches!(ended, Ended::TimedOut);
                let how = if stopped || last_line.is_empty() {
                    ended.word()
                } else {
                    last_line
                };
                return Ok(Err(AuxiliaryFailed { side: "ours", file: auxiliary.file.clone(), ended: how, says }));
            }
        }
    }

    let mut native_arguments = vec!["-L".to_string(), native_directory.display().to_string()];
    native_arguments.extend(native_externs(externs));
    let mut pipeline_arguments = Vec::new();
    if let Some(digest) = libraries {
        pipeline_arguments.extend(["--libraries".to_string(), digest]);
    }
    for word in macro_libraries {
        pipeline_arguments.extend(["--proc-macro".to_string(), word]);
    }
    for one in externs {
        pipeline_arguments.extend(["--extern".to_string(), one.for_the_pipeline()]);
    }
    Ok(Ok(Built { native_arguments, pipeline_arguments }))
}

/// `flags` for the host: without `--target`, and with `--extern proc_macro` as upstream adds for a proc macro
/// crate (`compiletest/src/runtest.rs`, `build_auxiliary`).
fn for_the_host(flags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut words = flags.iter();
    while let Some(word) = words.next() {
        if word == "--target" {
            words.next();
            continue;
        }
        out.push(word.clone());
    }
    out.extend(["--extern".to_string(), "proc_macro".to_string()]);
    out
}

/// The most `tools/pipeline-macro-program.sh` may take for one macro crate. Its first call in a store also builds
/// the guest crates every macro program links (`wasm-rustc-macro-guest` and its libraries), which takes more than
/// the 90 s a compile gets.
const MOST_A_MACRO_PROGRAM_TAKES: Duration = Duration::from_secs(600);

/// Makes the macro program and the metadata of a proc macro auxiliary with `tools/pipeline-macro-program.sh`
/// (`<crate name> <root source> <edition> --programs FILE --work DIR --source-dir TREE [--rustc-arg WORD]...`), puts
/// the program into the store with `wasm-rustc-run admit`, and returns `wasm-rustc-pipe`'s word for it,
/// `NAME=METADATA,PROGRAM`.
fn macro_program(
    setup: &Setup,
    auxiliary: &Auxiliary,
    tree: &Path,
    case_directory: &Path,
    index: usize,
) -> Result<Result<String, AuxiliaryFailed>, String> {
    let value_of = |name: &str| auxiliary.flags.windows(2).find(|pair| pair[0] == name).map(|pair| pair[1].clone());
    let edition = value_of("--edition").unwrap_or_else(|| "2015".to_string());
    let given_apart = ["--edition", "--crate-name", "--crate-type", "--target"];
    let mut more = Vec::new();
    let mut words = auxiliary.flags.iter();
    while let Some(word) = words.next() {
        if given_apart.contains(&word.as_str()) {
            words.next();
            continue;
        }
        more.extend(["--rustc-arg".to_string(), word.clone()]);
    }

    let standard_output = case_directory.join(format!("auxiliary-{index}.macro.out"));
    let standard_error = case_directory.join(format!("auxiliary-{index}.macro.err"));
    let work = case_directory.join(format!("auxiliary-{index}.macro-work"));
    let (ended, _) = run(
        Command::new(&setup.macro_program)
            .current_dir(tree)
            .env("WASM_RUSTC_STORE", &setup.store)
            .arg(&auxiliary.crate_name)
            .arg(tree.join(&auxiliary.in_tree))
            .arg(&edition)
            .arg("--programs")
            .arg(&setup.programs)
            .arg("--work")
            .arg(&work)
            // The tree is the source directory, so spans name the root `auxiliary/<file>.rs` as native rustc's do
            // (it builds the auxiliary from the tree with that relative path); without it they named `<file>.rs`.
            .arg("--source-dir")
            .arg(tree)
            .args(&more),
        &standard_output,
        &standard_error,
        MOST_A_MACRO_PROGRAM_TAKES,
    )?;
    let printed = lines_of(&standard_output).join(" ");
    let field = |name: &str| printed.split_whitespace().find_map(|word| word.strip_prefix(name)).map(str::to_string);
    let failed =
        |how: String, says: String| AuxiliaryFailed { side: "ours", file: auxiliary.file.clone(), ended: how, says };
    let (Ended::Exited(0), Some(metadata), Some(module)) = (&ended, field("metadata="), field("macro-program=")) else {
        let says = lines_of(&standard_error).last().cloned().unwrap_or_default();
        return Ok(Err(failed(format!("macro-program-{}", ended.word()), says)));
    };

    let admitted_output = case_directory.join(format!("auxiliary-{index}.admit.out"));
    let admitted_error = case_directory.join(format!("auxiliary-{index}.admit.err"));
    let (admitted, _) = run(
        Command::new(&setup.runner).env("WASM_RUSTC_STORE", &setup.store).arg("admit").arg(&module),
        &admitted_output,
        &admitted_error,
        setup.pipeline_limit,
    )?;
    let admitted_line = lines_of(&admitted_output).join(" ");
    let program = admitted_line.split_whitespace().find_map(|word| word.strip_prefix("program=")).map(str::to_string);
    match (admitted, program) {
        (Ended::Exited(0), Some(program)) => Ok(Ok(format!("{}={metadata},{program}", auxiliary.crate_name))),
        (admitted, _) => {
            let says = lines_of(&admitted_error).last().cloned().unwrap_or_default();
            Ok(Err(failed(format!("macro-program-admit-{}", admitted.word()), says)))
        }
    }
}
