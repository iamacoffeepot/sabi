//! `wasm-rustc-ui`: puts tests of rustc's own `tests/ui` to native rustc and to the programs, and compares.
//!
//! ```text
//! wasm-rustc-ui select --tests DIR --count N [--slice front-end|run-pass]
//! wasm-rustc-ui run --tests DIR --list FILE --work DIR --rustc FILE --library-source-on-host DIR
//!              --library-source-recorded PATH --pipe FILE --runner FILE --store DIR --programs FILE
//!              [--slice front-end|run-pass] [--jobs N] [--only-cases FILE] [--macro-program FILE]
//!              [--pipeline-limit-secs N] [--pipeline-floor-secs N] [--pipeline-factor N]
//!              --root DIR --sysroot DIR --upstream DIR
//!              [--libraries DIGEST] [--link-arguments "WORDS"] [--run-limit-secs N]
//! wasm-rustc-ui table --results FILE --causes FILE
//! wasm-rustc-ui rows --list FILE --results FILE
//! wasm-rustc-ui keep --results FILE --slice NAME --out DIR
//! wasm-rustc-ui join --before DIR --after DIR --slice NAME [--after-slice NAME] [--list FILE]
//! wasm-rustc-ui target [--slice front-end|run-pass]
//! ```
//!
//! `--jobs` is how many cases run at once (8 when not given, never more than 24). A run of the programs is
//! stopped after the floor (30 seconds) plus the factor (20) times what native rustc took on the same
//! case, and never later than the limit (90 seconds). `--only-cases` names a file of case names, one per
//! line, and leaves out every other case of the listed test files.
//!
//! `select` prints N test files of the slice chosen evenly across the top-level directories, one path per
//! line, relative to DIR. `run` prints one line per case (a test file, or one revision of it), status
//! first, then `name=value` fields separated by tabs: `same`, `differ` or `skip`. A value names a host path by a
//! placeholder: `$ROOT` for `--root` (the workspace root), `$SYSROOT` for `--sysroot` (native rustc's) and
//! `$UPSTREAM` for `--upstream` (`host_paths.rs`). `table` reads those
//! lines and a file of causes and prints the counts by cause in Markdown. `rows` checks that a run gave
//! every listed test a row and nothing else (`rows.rs`). `keep` writes a run's compact kept form
//! (`keep.rs`), and `join` compares two kept forms by case id (`join.rs`).
//!
//! The slice `run-pass` takes the tests upstream builds and runs: both sides build for `wasm32-wasip1`
//! (`--link-arguments` are further words for `wasm-rustc-pipe compile`: the C library of that target), and each
//! module is run with `wasm-rustc-run exec` (`--runner`), and what it wrote and how it ended are compared too.
//!
//! The two sides are compared with each other, both produced now. The expected-output files beside the
//! tests are not read.

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "CLI binary prints its result lines and complaints")]

mod auxiliary;
mod compare;
mod directives;
mod host_paths;
mod join;
mod json;
mod keep;
mod outside;
mod plan;
mod rows;
mod select;
mod sides;
mod table;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use host_paths::HostPaths;
use plan::Slice;
use sides::{NativeMode, PipelineMode, Setup};

/// The most cases a run may ask to run at once; a smaller host asks for fewer.
const MOST_JOBS: usize = 24;
/// What `--jobs` is when it is not given: a shared host's default.
const USUAL_JOBS: usize = 8;

fn arguments() -> Result<(String, BTreeMap<String, String>), String> {
    let mut words = env::args().skip(1);
    let command = words.next().ok_or(
        "usage: wasm-rustc-ui <select|run|table|rows|keep|join|target> ...; see crates/wasm-rustc-ui/src/main.rs",
    )?;
    let mut values = BTreeMap::new();
    while let Some(flag) = words.next() {
        let name = flag.strip_prefix("--").ok_or_else(|| format!("`{flag}` is not a flag"))?;
        let value = words.next().ok_or_else(|| format!("{flag} needs a value"))?;
        values.insert(name.to_string(), value);
    }
    Ok((command, values))
}

fn slice_of(values: &BTreeMap<String, String>) -> Result<Slice, String> {
    let word = values.get("slice").map_or("front-end", String::as_str);
    Slice::from_word(word).ok_or_else(|| format!("--slice {word}: the slices are `front-end` and `run-pass`"))
}

fn required<'a>(values: &'a BTreeMap<String, String>, name: &str) -> Result<&'a str, String> {
    values.get(name).map(String::as_str).ok_or_else(|| format!("--{name} is required"))
}

/// One field of a result line, its host paths replaced by their placeholders (`host_paths.rs`) before it is cut to
/// 200 characters, so a record reads the same on any host. Tabs and line ends inside a value would break the line.
fn field(paths: &HostPaths, name: &str, value: &str) -> String {
    let clean: String = paths
        .replace(value)
        .chars()
        .map(|character| {
            if character == '\t' || character == '\n' || character == '\r' {
                ' '
            } else {
                character
            }
        })
        .take(200)
        .collect();
    format!("\t{name}={clean}")
}

/// The tree layout of a test that names files above its directory; an error is the skip's detail. A test
/// with auxiliaries keeps the skip: they are built from `<tree>/auxiliary`, where such a tree has none.
fn outside_layout(test_file: &Path, text: &str, plan: &plan::Plan) -> Result<outside::Layout, String> {
    if !plan.auxiliaries.is_empty() {
        return Err("../ with auxiliaries".to_string());
    }
    let directory = test_file.parent().ok_or("a test path without a directory")?;
    outside::layout(directory, text, Path::is_file).map_err(|reason| format!("../: {reason}"))
}

/// Where a case's files go: `<work>/cases/<test file without .rs>.case`, and a revision's in a directory of its name
/// below that. A case empties its directory when it starts, so the directory must never hold another case's: a test
/// directory (`modules/mod_dir_simple/`) can have a test file's name (`modules/mod_dir_simple.rs`), and no directory
/// of `tests/ui` ends in `.case`.
fn case_directory(work: &Path, case_name: &str) -> PathBuf {
    match case_name.split_once('#') {
        Some((file, revision)) => work.join("cases").join(format!("{file}.case")).join(revision),
        None => work.join("cases").join(format!("{case_name}.case")),
    }
}

/// Runs both sides on one planned case and returns its result line.
#[allow(clippy::too_many_lines, reason = "ported whole from the frozen runner; split when it next changes")]
fn compare_case(
    setup: &Setup,
    slice: Slice,
    test_file: &Path,
    case_name: &str,
    plan: &plan::Plan,
    layout: &outside::Layout,
    work: &Path,
) -> Result<String, String> {
    let paths = &setup.host_paths;
    let case_directory = case_directory(work, case_name);
    let tree = sides::source_tree(test_file, &case_directory, plan.reads_its_directory, layout)?;
    let file_name = test_file.file_name().ok_or("a test path without a file name")?;
    let root = layout.prefix.join(file_name).to_string_lossy().into_owned();
    fs::write(case_directory.join("flags"), plan.flags.join(" ")).map_err(|error| error.to_string())?;

    let (native_asked, ours_asked) = match slice {
        Slice::FrontEnd => (NativeMode::Check, PipelineMode::Analyse),
        Slice::RunPass => (NativeMode::Run, PipelineMode::Link),
    };
    let built = if plan.auxiliaries.is_empty() {
        sides::Built::nothing(setup)
    } else {
        let in_the_tree = tree.join("auxiliary");
        let directory = test_file.parent().ok_or("a test path without a directory")?;
        let has_auxiliaries = directory.join("auxiliary").is_dir();
        if has_auxiliaries && !in_the_tree.is_dir() {
            sides::copy_directory(&directory.join("auxiliary"), &in_the_tree)?;
        }
        let wants_minicore =
            plan.auxiliaries.iter().any(|auxiliary| auxiliary.in_tree.starts_with(auxiliary::MINICORE_DIRECTORY));
        if wants_minicore {
            let place = tree.join(auxiliary::MINICORE_DIRECTORY);
            fs::create_dir_all(&place).map_err(|error| format!("{}: {error}", place.display()))?;
            fs::copy(&setup.minicore, place.join(auxiliary::MINICORE_FILE))
                .map_err(|error| format!("{}: {error}", setup.minicore.display()))?;
        }
        match sides::auxiliaries(setup, &plan.auxiliaries, &plan.externs, &tree, &case_directory)? {
            Ok(built) => built,
            Err(failed) => return Ok(auxiliary_failed(paths, case_name, plan, &failed)),
        }
    };
    let mut native =
        sides::native(setup, native_asked, &tree, &root, &plan.flags, &plan.environment, &built, &case_directory)?;
    // A tree of a whole directory is imported into the store file by file before analyse starts: 920 files
    // (`parser/`) took more than 33 s at load 85 and 1.6 s alone. Such a case gets the most a case may take.
    let limit = if plan.reads_its_directory {
        setup.pipeline_limit
    } else {
        setup.limit_after(native.took)
    };
    let ours = sides::pipeline(
        setup,
        ours_asked,
        limit,
        &tree,
        &root,
        &plan.flags,
        &plan.environment,
        &built,
        &case_directory,
    )?;
    if ours.outcome == "refused" {
        let line = format!(
            "skip{}{}{}{}",
            field(paths, "case", case_name),
            field(paths, "mode", plan.mode.word()),
            field(paths, "why", "flag-not-carried"),
            field(paths, "detail", &ours.complaint)
        );
        return Ok(line);
    }

    let expectation_met = native.accepted() == plan.mode.expects_success();
    let expectation = if expectation_met {
        "met"
    } else {
        "unmet"
    };
    let ours_decided = ours.outcome == "pass" || ours.outcome == "fail";
    let agrees = |native: &sides::Native| {
        let native_decided = native.outcome == "pass" || native.outcome == "fail";
        native_decided && ours_decided && native.accepted() == ours.accepted()
    };
    let mut same_outcome = agrees(&native);
    let mut difference = compare::diagnostics(&native.diagnostics, &ours.diagnostics);
    let mut native_mode = match slice {
        Slice::FrontEnd => "check",
        Slice::RunPass => "build",
    };

    // The analyse program has no "check only": it always lowers, and so also reports what only code
    // generation finds. When it says more than native rustc's check, native rustc is asked to build, and
    // if the two then agree in full the case is equal, and its line says which native run it equals.
    let ours_says_more =
        difference.as_ref().is_some_and(|difference| difference.kind == "extra" || difference.kind == "both");
    if slice == Slice::FrontEnd && ours_decided && ours_says_more {
        let built = sides::native(
            setup,
            NativeMode::Build,
            &tree,
            &root,
            &plan.flags,
            &plan.environment,
            &built,
            &case_directory,
        )?;
        let equal_to_the_build = agrees(&built) && built.diagnostics == ours.diagnostics;
        if equal_to_the_build {
            native = built;
            same_outcome = true;
            difference = None;
            native_mode = "build";
        }
    }
    // A diagnostic that analyse printed and did not put into its result is still a difference; it is
    // told apart from one that analyse never produced.
    let mut printed_then_result = ours.program_standard_error.clone();
    printed_then_result.extend(ours.diagnostics.iter().cloned());
    let only_printed = !ours.program_standard_error.is_empty() && printed_then_result == native.lines;
    if let Some(difference) = difference.as_mut()
        && only_printed
    {
        difference.kind = "standard-error-only";
    }
    // The two texts of a result that are not diagnostics: standard output, and what rustc wrote to standard
    // error beside its diagnostics. Each must equal native rustc's, byte for byte.
    let same_output = native.standard_output == ours.standard_output;
    let same_text = native.text == ours.text;
    let compiled_the_same = same_outcome && difference.is_none() && same_output && same_text;
    // A test that is run: both modules in Wasmtime, and what each wrote and how it ended must be equal.
    // `not-linked` is a crate both sides accepted that the programs did not link (`back-end=` says how it ended).
    let mut run_fields = String::new();
    let ran_the_same = match (slice, &native.module, &ours.module) {
        (Slice::FrontEnd, _, _) => true,
        (Slice::RunPass, Some(native_module), Some(our_module)) => {
            let native_ran = sides::run_module(setup, native_module, &plan.run_arguments, &plan.run_environment)?;
            let we_ran = sides::run_module(setup, our_module, &plan.run_arguments, &plan.run_environment)?;
            let mut differs_in = Vec::new();
            if native_ran.ended != we_ran.ended {
                differs_in.push("how-it-ended");
            }
            if native_ran.standard_output != we_ran.standard_output {
                differs_in.push("standard-output");
            }
            if native_ran.standard_error != we_ran.standard_error {
                differs_in.push("standard-error");
            }
            run_fields.push_str(&field(paths, "native-run", &native_ran.ended));
            run_fields.push_str(&field(paths, "ours-run", &we_ran.ended));
            if differs_in.is_empty() {
                run_fields.push_str(&field(paths, "run", "same"));
            } else {
                let first_line = |bytes: &[u8]| String::from_utf8_lossy(bytes).lines().next().unwrap_or("").to_string();
                run_fields.push_str(&field(paths, "run", "differs"));
                run_fields.push_str(&field(paths, "run-differs-in", &differs_in.join(",")));
                run_fields.push_str(&field(paths, "native-run-says", &first_line(&native_ran.standard_error)));
                run_fields.push_str(&field(paths, "ours-run-says", &first_line(&we_ran.standard_error)));
            }
            differs_in.is_empty()
        }
        (Slice::RunPass, None, None) => {
            run_fields.push_str(&field(paths, "run", "neither-built"));
            true
        }
        (Slice::RunPass, Some(_), None) => {
            run_fields.push_str(&field(paths, "run", "not-linked"));
            false
        }
        (Slice::RunPass, None, Some(_)) => {
            run_fields.push_str(&field(paths, "run", "only-ours-built"));
            false
        }
    };
    let equal = compiled_the_same && ran_the_same;
    let status = if equal {
        "same"
    } else {
        "differ"
    };

    let mut line = format!(
        "{status}{}{}{}{}{}{}",
        field(paths, "case", case_name),
        field(paths, "mode", plan.mode.word()),
        field(paths, "native", &native.outcome),
        field(paths, "ours", &ours.outcome),
        field(paths, "expectation", expectation),
        field(
            paths,
            "back-end",
            if ours.back_end.is_empty() {
                "none"
            } else {
                &ours.back_end
            }
        ),
    );
    line.push_str(&field(paths, "native-mode", native_mode));
    line.push_str(&field(paths, "native-millis", &native.took.as_millis().to_string()));
    line.push_str(&field(paths, "ours-millis", &ours.took.as_millis().to_string()));
    line.push_str(&run_fields);
    if native.host_path_replaced {
        line.push_str(&field(paths, "library-path", "replaced"));
    }
    if !native.standard_output.is_empty() || !ours.standard_output.is_empty() {
        let native_printed = if native.standard_output.is_empty() {
            "nothing"
        } else {
            "written"
        };
        let ours_printed = if same_output {
            "the-same"
        } else if !ours.standard_output.is_empty() {
            "other-text"
        } else if ours.program_standard_output == native.standard_output {
            "printed-and-not-in-result"
        } else {
            "nothing"
        };
        line.push_str(&field(paths, "native-stdout", native_printed));
        line.push_str(&field(paths, "ours-stdout", ours_printed));
    }
    if !same_text {
        let first_lacking = |from: &[String], other: &[String]| {
            from.iter().find(|line| !other.contains(line)).cloned().unwrap_or_default()
        };
        line.push_str(&field(paths, "text", "differs"));
        line.push_str(&field(paths, "native-text", &first_lacking(&native.text, &ours.text)));
        line.push_str(&field(paths, "ours-text", &first_lacking(&ours.text, &native.text)));
    }
    if status == "differ" {
        let outcome_word = if same_outcome {
            "same"
        } else {
            "differs"
        };
        line.push_str(&field(paths, "outcome", outcome_word));
        match &difference {
            Some(difference) => {
                line.push_str(&field(paths, "kind", difference.kind));
                line.push_str(&field(paths, "place", &difference.place));
                line.push_str(&field(paths, "native-says", &difference.native));
                line.push_str(&field(paths, "ours-says", &difference.ours));
                if let Some((native_has, ours_has)) = &difference.values {
                    line.push_str(&field(paths, "native-detail", native_has));
                    line.push_str(&field(paths, "ours-detail", ours_has));
                }
            }
            None => line.push_str(&field(paths, "kind", "none")),
        }
        if ours.outcome == "timeout" {
            line.push_str(&field(paths, "limit-millis", &limit.as_millis().to_string()));
        }
        if !ours.complaint.is_empty() {
            line.push_str(&field(paths, "complaint", &ours.complaint));
        }
        if let Some(first) = ours.program_standard_error.iter().find(|line| !line.trim().is_empty()) {
            line.push_str(&field(paths, "ours-printed", &compare::signature(first)));
        }
        if let Some(panic) = ours.program_standard_error.iter().find(|line| line.contains("panicked at")) {
            line.push_str(&field(paths, "ours-panic", panic));
        }
    }
    if !plan.unknown_directives.is_empty() {
        line.push_str(&field(paths, "unknown-directives", &plan.unknown_directives.join(",")));
    }
    Ok(line)
}

/// The line of a case whose auxiliary one side could not build. Native rustc failing is a case that cannot
/// apply (upstream's test tool stops there too); the programs failing where native rustc built it is a
/// difference, with the auxiliary's name as its place.
fn auxiliary_failed(paths: &HostPaths, case_name: &str, plan: &plan::Plan, failed: &sides::AuxiliaryFailed) -> String {
    let detail = format!("{} {}", failed.file, failed.ended);
    if failed.side == "native" {
        return format!(
            "skip{}{}{}{}",
            field(paths, "case", case_name),
            field(paths, "mode", plan.mode.word()),
            field(paths, "why", "auxiliary-fails-natively"),
            field(paths, "detail", &detail)
        );
    }
    let mut line = format!(
        "differ{}{}{}{}",
        field(paths, "case", case_name),
        field(paths, "mode", plan.mode.word()),
        field(paths, "native", "auxiliary-built"),
        field(paths, "ours", "auxiliary-failed"),
    );
    line.push_str(&field(paths, "outcome", "differs"));
    line.push_str(&field(paths, "kind", "auxiliary"));
    line.push_str(&field(paths, "place", &failed.file));
    line.push_str(&field(paths, "ours-says", &compare::signature(&failed.says)));
    line.push_str(&field(paths, "complaint", &failed.ended));
    line
}

/// Every result line of one test file.
fn run_file(
    setup: &Setup,
    slice: Slice,
    tests: &Path,
    relative: &str,
    work: &Path,
    only: Option<&BTreeSet<String>>,
) -> Vec<String> {
    let paths = &setup.host_paths;
    let test_file = tests.join(relative);
    let text = match select::read_text(&test_file) {
        Ok(text) => text,
        Err(error) => {
            return vec![format!(
                "skip{}{}{}",
                field(paths, "case", relative),
                field(paths, "why", "unreadable"),
                field(paths, "detail", &error)
            )];
        }
    };
    let file_name = relative.rsplit('/').next().unwrap_or(relative);
    let stem = relative.strip_suffix(".rs").unwrap_or(relative);
    let mut lines = Vec::new();
    let auxiliary_directory = test_file.parent().map_or_default(|directory| directory.join("auxiliary"));
    let read_auxiliary = |file: &str| select::read_text(&auxiliary_directory.join(file)).ok();
    for case in plan::cases(file_name, &text, slice, &read_auxiliary) {
        let case_name =
            case.revision.as_ref().map_or_else(|| stem.to_string(), |revision| format!("{stem}#{revision}"));
        if only.is_some_and(|only| !only.contains(&case_name)) {
            continue;
        }
        let reaches_outside = text.contains("../");
        let layout = match &case.plan {
            Ok(plan) if plan.reads_its_directory && reaches_outside => {
                outside_layout(&test_file, &text, plan).map_err(|detail| ("reads-outside-its-directory", detail))
            }
            _ => Ok(outside::Layout { prefix: PathBuf::new(), files: Vec::new() }),
        };
        let waits_on_the_macro_tool =
            case.plan.as_ref().is_ok_and(|plan| plan.auxiliaries.iter().any(|one| one.proc_macro));
        let layout = if waits_on_the_macro_tool && !setup.macro_program.is_file() {
            Err(("needs-a-proc-macro-crate", format!("no {}", setup.macro_program.display())))
        } else {
            layout
        };
        let line = match (&case.plan, layout) {
            (Err(skip), _) => format!(
                "skip{}{}{}{}",
                field(paths, "case", &case_name),
                field(paths, "mode", case.mode.word()),
                field(paths, "why", skip.why),
                field(paths, "detail", &skip.detail)
            ),
            (Ok(_), Err((why, detail))) => format!(
                "skip{}{}{}{}",
                field(paths, "case", &case_name),
                field(paths, "mode", case.mode.word()),
                field(paths, "why", why),
                field(paths, "detail", &detail)
            ),
            (Ok(plan), Ok(layout)) => compare_case(setup, slice, &test_file, &case_name, plan, &layout, work)
                .unwrap_or_else(|error| {
                    format!(
                        "skip{}{}{}{}",
                        field(paths, "case", &case_name),
                        field(paths, "mode", case.mode.word()),
                        field(paths, "why", "runner-error"),
                        field(paths, "detail", &error)
                    )
                }),
        };
        lines.push(line);
    }
    lines
}

fn run(values: &BTreeMap<String, String>) -> Result<(), String> {
    let tests = PathBuf::from(required(values, "tests")?);
    let work = PathBuf::from(required(values, "work")?);
    let list = fs::read_to_string(required(values, "list")?).map_err(|error| format!("--list: {error}"))?;
    let files: Vec<&str> = list.lines().filter(|line| !line.trim().is_empty()).collect();
    let slice = slice_of(values)?;
    let asked: usize =
        values.get("jobs").map_or(Ok(USUAL_JOBS), |jobs| jobs.parse()).map_err(|_| "--jobs is not a number")?;
    let seconds = |name: &str, usual: u64| -> Result<Duration, String> {
        let value =
            values.get(name).map_or(Ok(usual), |text| text.parse()).map_err(|_| format!("--{name} is not a number"))?;
        Ok(Duration::from_secs(value))
    };
    let pipeline_factor: u32 = values
        .get("pipeline-factor")
        .map_or(Ok(20), |text| text.parse())
        .map_err(|_| "--pipeline-factor is not a number")?;
    // With `--only-cases`, a file of case names: the other cases of the listed files are not run.
    let only: Option<BTreeSet<String>> = match values.get("only-cases") {
        Some(path) => {
            let text = fs::read_to_string(path).map_err(|error| format!("--only-cases: {error}"))?;
            Some(text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_string).collect())
        }
        None => None,
    };
    let jobs = asked.clamp(1, MOST_JOBS);
    let programs = PathBuf::from(required(values, "programs")?);
    let analyse_module = fs::read_to_string(&programs)
        .map_err(|error| format!("--programs: {error}"))?
        .lines()
        .find_map(|line| line.strip_prefix("analyse=").map(str::to_string))
        .ok_or("the programs file has no `analyse=<digest>` line")?;
    let setup = Setup {
        rustc: PathBuf::from(required(values, "rustc")?),
        library_source_on_host: required(values, "library-source-on-host")?.to_string(),
        library_source_recorded: required(values, "library-source-recorded")?.to_string(),
        pipe: PathBuf::from(required(values, "pipe")?),
        runner: PathBuf::from(required(values, "runner")?),
        store: PathBuf::from(required(values, "store")?),
        analyse_module,
        programs,
        native_limit: Duration::from_secs(60),
        pipeline_limit: seconds("pipeline-limit-secs", 90)?,
        pipeline_floor: seconds("pipeline-floor-secs", 30)?,
        pipeline_factor,
        libraries: values.get("libraries").cloned(),
        minicore: tests
            .parent()
            .map_or_default(|tests_root| tests_root.join("auxiliary").join(auxiliary::MINICORE_FILE)),
        link_arguments: values
            .get("link-arguments")
            .map_or_default(|words| words.split_whitespace().map(str::to_string).collect()),
        run_limit: seconds("run-limit-secs", 30)?,
        macro_program: PathBuf::from(values.get("macro-program").map_or("", String::as_str)),
        host_paths: HostPaths::new(
            Path::new(required(values, "root")?),
            Path::new(required(values, "sysroot")?),
            Path::new(required(values, "upstream")?),
        ),
    };
    fs::create_dir_all(&work).map_err(|error| format!("{}: {error}", work.display()))?;

    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Vec<String>>> = Mutex::new(vec![Vec::new(); files.len()]);
    thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    let Some(relative) = files.get(index) else {
                        break;
                    };
                    let lines = run_file(&setup, slice, &tests, relative, &work, only.as_ref());
                    let done = index + 1;
                    if done.is_multiple_of(25) {
                        eprintln!("wasm-rustc-ui: {done} of {} files started", files.len());
                    }
                    results.lock().expect("a worker panicked")[index] = lines;
                }
            });
        }
    });
    for lines in results.into_inner().expect("a worker panicked") {
        for line in lines {
            println!("{line}");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let outcome = arguments().and_then(|(command, values)| match command.as_str() {
        "select" => {
            let count: usize = required(&values, "count")?.parse().map_err(|_| "--count is not a number")?;
            for path in select::evenly(Path::new(required(&values, "tests")?), count, slice_of(&values)?)? {
                println!("{path}");
            }
            Ok(())
        }
        "run" => run(&values),
        "target" => {
            println!("{}", slice_of(&values)?.target());
            Ok(())
        }
        "table" => {
            let results =
                fs::read_to_string(required(&values, "results")?).map_err(|error| format!("--results: {error}"))?;
            let causes =
                fs::read_to_string(required(&values, "causes")?).map_err(|error| format!("--causes: {error}"))?;
            print!("{}", table::render(&results, &causes)?);
            Ok(())
        }
        "rows" => {
            let list = fs::read_to_string(required(&values, "list")?).map_err(|error| format!("--list: {error}"))?;
            let results =
                fs::read_to_string(required(&values, "results")?).map_err(|error| format!("--results: {error}"))?;
            let report = rows::check(&list, &results);
            print!("{}", report.lines());
            if report.is_whole() {
                Ok(())
            } else {
                Err("the run's rows are not one for every listed case".to_string())
            }
        }
        "keep" => {
            let results =
                fs::read_to_string(required(&values, "results")?).map_err(|error| format!("--results: {error}"))?;
            let out = Path::new(required(&values, "out")?);
            let kept = keep::write(&results, required(&values, "slice")?, out)?;
            println!("kept slice={} cases={kept} in={}", required(&values, "slice")?, out.display());
            Ok(())
        }
        "join" => {
            let slice = required(&values, "slice")?;
            let before = join::Kept::read(Path::new(required(&values, "before")?), slice)?;
            let after_slice = values.get("after-slice").map_or(slice, String::as_str);
            let after = join::Kept::read(Path::new(required(&values, "after")?), after_slice)?;
            let listed = match values.get("list") {
                Some(path) => Some(fs::read_to_string(path).map_err(|error| format!("--list: {error}"))?),
                None => None,
            };
            print!("{}", join::join(&before, &after, listed.as_deref()).render());
            Ok(())
        }
        other => Err(format!("unknown command `{other}`")),
    });
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wasm-rustc-ui: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::case_directory;
    use std::path::Path;

    /// Catches a case whose directory holds another's, which its start empties while the other runs beside it.
    #[test]
    fn no_case_directory_holds_another() {
        let work = Path::new("/work");
        let file = case_directory(work, "modules/mod_dir_simple");
        let beside = case_directory(work, "modules/mod_dir_simple/load_another_mod");
        let revision = case_directory(work, "modules/mod_dir_simple/test#a");
        assert!(!beside.starts_with(&file));
        assert!(!revision.starts_with(&file));
        assert!(!revision.starts_with(&beside));
    }
}
