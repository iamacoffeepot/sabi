//! `wasm-rustc-diff`: the differential comparison of the corpus between two ways of compiling it.
//!
//! ```text
//! wasm-rustc-diff record [--corpus DIR] [--work DIR] [PROGRAM...]
//! wasm-rustc-diff check --left SIDE --right SIDE [--expect NAME=CHANNEL,...]... [--corpus DIR] [--work DIR] [PROGRAM...]
//! wasm-rustc-diff file SOURCE --left SIDE --right SIDE [--whole-directory] [--work DIR] -- <rustc flags>
//! ```
//!
//! A SIDE is `reference` (what `record` wrote for this Rust version); `native` followed by extra rustc
//! flags in the same argument, such as `"native -C opt-level=0"`; or `pipeline` followed by a programs
//! file for `wasm-rustc-pipe` and extra rustc flags (`pipeline-twice` for every program run twice and compared). The Rust version is `WASM_RUSTC_VERSION`.
//!
//! `record` writes native rustc's observation of each program to `<corpus>/reference/<version>/` and fails
//! if a program did not do what its `//@ expect:` line says.
//!
//! `check` prints one line per program, status first, and a last line that says what was compared and what
//! was not. It exits 0 when the programs that differ, and the channels they differ in, are exactly those
//! given with `--expect` (none by default).
//!
//! `file` compares one plain source file that is not of the corpus's shape (no `support.rs`, no
//! `rp_main`), such as a file of rustc's own tests: each side compiles it with exactly the flags after
//! `--`, which must hold `--target` (a crate name is taken from the file's name when
//! they hold none, as native rustc does), followed by the side's own extra flags first. What is compared
//! is whether it compiled and every diagnostic line, by the same rules as the corpus (a linker's own
//! error line, library source on the native side); the output is never run, and the `reference` side
//! does not exist. rustc runs in the file's directory, so a diagnostic names the file alone. The
//! pipeline's source tree is the file alone, or its whole directory with `--whole-directory` (a file
//! whose `mod` items are in sibling files). The lines are `check`'s; the exit status is 0 when the two
//! sides are the same, 1 when they differ or a side could not be observed. Run with `RUSTC_BOOTSTRAP=1`, as
//! a file of rustc's own tests with `#![feature]` needs, native rustc reads it and the pipeline side passes
//! `--allow-unstable-features`, so both sides allow unstable features or neither does.

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "CLI binary prints to stdout/stderr")]

mod compare;
mod corpus;
mod engine;
mod native;
mod observation;
mod pipeline;
mod side;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use compare::Channel;
use corpus::{Corpus, Expectation, Program};
use engine::Engine;
use observation::{Observation, Outcome};
use side::Side;
use side::Sources;

struct Arguments {
    command: String,
    corpus: PathBuf,
    work: PathBuf,
    left: Option<String>,
    right: Option<String>,
    expected: BTreeMap<String, BTreeSet<Channel>>,
    /// The names after the flags: the corpus programs to take, or for `file` the one source file.
    programs: Vec<String>,
    whole_directory: bool,
    /// What follows `--`: the rustc flags of a plain source file.
    rustc_flags: Vec<String>,
}

/// One `--expect` value: `<program>=<channel>[,<channel>...]`.
fn parse_expected(text: &str, expected: &mut BTreeMap<String, BTreeSet<Channel>>) -> Result<(), String> {
    let (name, channels) =
        text.split_once('=').ok_or_else(|| format!("--expect `{text}` is not NAME=CHANNEL[,CHANNEL...]"))?;
    for word in channels.split(',') {
        let channel = Channel::from_word(word)
            .ok_or_else(|| format!("--expect `{text}`: `{word}` is not one of {}", compare::COMPARED))?;
        expected.entry(name.to_string()).or_default().insert(channel);
    }
    Ok(())
}

fn parse_arguments(rust_version: &str) -> Result<Arguments, String> {
    let mut words = env::args().skip(1);
    let command = words
        .next()
        .ok_or("usage: wasm-rustc-diff <record|check> ...; see the top of harness/wasm-rustc-diff/src/main.rs")?;
    let mut arguments = Arguments {
        command,
        corpus: PathBuf::from("corpus"),
        work: PathBuf::from("build").join("verify").join("diff").join(rust_version),
        left: None,
        right: None,
        expected: BTreeMap::new(),
        programs: Vec::new(),
        whole_directory: false,
        rustc_flags: Vec::new(),
    };
    while let Some(word) = words.next() {
        let mut value = |flag: &str| words.next().ok_or_else(|| format!("{flag} needs a value"));
        match word.as_str() {
            "--corpus" => arguments.corpus = PathBuf::from(value("--corpus")?),
            "--work" => arguments.work = PathBuf::from(value("--work")?),
            "--left" => arguments.left = Some(value("--left")?),
            "--right" => arguments.right = Some(value("--right")?),
            "--expect" => parse_expected(&value("--expect")?, &mut arguments.expected)?,
            "--whole-directory" => arguments.whole_directory = true,
            "--" => arguments.rustc_flags.extend(words.by_ref()),
            flag if flag.starts_with("--") => return Err(format!("unknown flag `{flag}`")),
            _ => arguments.programs.push(word),
        }
    }
    Ok(arguments)
}

fn did_as_expected(expectation: Expectation, outcome: &Outcome) -> bool {
    matches!(
        (expectation, outcome),
        (Expectation::Returns, Outcome::Returned { .. })
            | (Expectation::Traps, Outcome::Trapped { .. })
            | (Expectation::Fails, Outcome::CompileFailed)
    )
}

/// Writes native rustc's observation of each program as the reference for this Rust version.
/// Where a corpus's programs are, for a side.
fn sources_of(corpus: &Corpus, rust_version: &str) -> Sources {
    Sources {
        directory: corpus.source_directory(),
        target: corpus::TARGET.to_string(),
        references: Some(corpus.reference_directory(rust_version)),
    }
}

fn record(arguments: &Arguments, corpus: &Corpus, programs: &[Program], rust_version: &str) -> Result<bool, String> {
    let engine = Engine::prepare(&arguments.work)?;
    let sources = sources_of(corpus, rust_version);
    let native = Side::parse("native", &sources, rust_version, &arguments.work.join("record"))?;
    let directory = corpus.reference_directory(rust_version);
    fs::create_dir_all(&directory).map_err(|error| format!("cannot create {}: {error}", directory.display()))?;

    let recording_everything = arguments.programs.is_empty();
    if recording_everything {
        let stale = fs::read_dir(&directory).map_err(|error| error.to_string())?;
        for entry in stale {
            let path = entry.map_err(|error| error.to_string())?.path();
            fs::remove_file(&path).map_err(|error| format!("cannot remove {}: {error}", path.display()))?;
        }
    }

    let mut unexpected = 0;
    for program in programs {
        let observation = native.observe(program, &engine).map_err(|error| format!("{}: {error}", program.name))?;
        let path = side::reference_file(&directory, program);
        fs::write(&path, observation.to_text()).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        let status = if did_as_expected(program.expectation, &observation.outcome) {
            "recorded"
        } else {
            unexpected += 1;
            "UNEXPECTED"
        };
        println!(
            "{status} program={} expected={} outcome={} diagnostics={}",
            program.name,
            program.expectation.word(),
            observation.outcome.word(),
            observation.diagnostics.len()
        );
    }
    println!(
        "wasm-rustc-diff recorded={} unexpected={unexpected} rust={rust_version} reference={}",
        programs.len(),
        directory.display()
    );
    Ok(unexpected == 0)
}

fn channel_words(channels: &BTreeSet<Channel>) -> String {
    let words: Vec<&str> = channels.iter().map(|channel| channel.word()).collect();
    words.join(",")
}

/// One token for a side in the summary line: `native[-C,opt-level=0]`.
fn side_token(text: &str) -> String {
    let mut words = text.split_whitespace();
    let kind = words.next().unwrap_or("");
    let flags: Vec<&str> = words.collect();
    if flags.is_empty() {
        kind.to_string()
    } else {
        format!("{kind}[{}]", flags.join(","))
    }
}

struct Tally {
    same: usize,
    differing: usize,
    differing_as_expected: usize,
    errors: usize,
    wrong: usize,
}

fn check_program(
    program: &Program,
    left: Result<Observation, String>,
    right: Result<Observation, String>,
    expected: Option<&BTreeSet<Channel>>,
    tally: &mut Tally,
) {
    let (left, right) = match (left, right) {
        (Ok(left), Ok(right)) => (left, right),
        (left, right) => {
            tally.errors += 1;
            for (side, result) in [("left", left), ("right", right)] {
                if let Err(error) = result {
                    println!("ERROR program={} side={side}: {error}", program.name);
                }
            }
            return;
        }
    };

    let differences = compare::compare(&left, &right);
    let found: BTreeSet<Channel> = differences.iter().map(|difference| difference.channel).collect();
    let none = BTreeSet::new();
    let wanted = expected.unwrap_or(&none);
    let as_expected = &found == wanted;
    if !as_expected {
        tally.wrong += 1;
    }

    if found.is_empty() {
        tally.same += 1;
        let status = if as_expected {
            "same"
        } else {
            "SAME-BUT-EXPECTED-TO-DIFFER"
        };
        println!(
            "{status} program={} outcome={} expected-channels={}",
            program.name,
            left.outcome.word(),
            channel_words(wanted)
        );
    } else {
        tally.differing += 1;
        tally.differing_as_expected += usize::from(as_expected);
        let status = if as_expected {
            "differs-as-expected"
        } else {
            "DIFF"
        };
        println!(
            "{status} program={} channels={} expected-channels={}",
            program.name,
            channel_words(&found),
            channel_words(wanted)
        );
        for difference in &differences {
            println!("  {}: {}", difference.channel.word(), difference.detail);
        }
    }
    if let Some(note) = compare::trap_reason_note(&left, &right) {
        println!("  note: both trapped, worded differently (not compared): {note}");
    }
}

/// The two lists the last line of a comparison carries: what was compared and what was not.
struct Scope {
    compared: &'static str,
    not_compared: &'static str,
}

fn check(
    arguments: &Arguments,
    sources: &Sources,
    programs: &[Program],
    rust_version: &str,
    scope: &Scope,
) -> Result<bool, String> {
    let left_text = arguments.left.as_deref().ok_or("a comparison needs --left SIDE")?;
    let right_text = arguments.right.as_deref().ok_or("a comparison needs --right SIDE")?;
    let engine = Engine::prepare(&arguments.work)?;
    let left = Side::parse(left_text, sources, rust_version, &arguments.work.join("left"))?;
    let right = Side::parse(right_text, sources, rust_version, &arguments.work.join("right"))?;

    for name in arguments.expected.keys() {
        let is_checked = programs.iter().any(|program| &program.name == name);
        if !is_checked {
            return Err(format!("--expect names `{name}`, which is not among the programs checked"));
        }
    }

    let mut tally = Tally { same: 0, differing: 0, differing_as_expected: 0, errors: 0, wrong: 0 };
    for program in programs {
        let expected = arguments.expected.get(&program.name);
        check_program(program, left.observe(program, &engine), right.observe(program, &engine), expected, &mut tally);
    }

    let passed = tally.wrong == 0 && tally.errors == 0;
    let verdict = if passed {
        "pass"
    } else {
        "FAIL"
    };
    println!(
        "{verdict} wasm-rustc-diff programs={} same={} differing={} differing-as-expected={} errors={} rust={rust_version} left={} right={} compared={} not-compared={}",
        programs.len(),
        tally.same,
        tally.differing,
        tally.differing_as_expected,
        tally.errors,
        side_token(left_text),
        side_token(right_text),
        scope.compared,
        scope.not_compared,
    );
    Ok(passed)
}

/// `wasm-rustc-diff file`: one plain source file with its own flags, compared between two sides.
fn check_file(arguments: &Arguments, rust_version: &str) -> Result<bool, String> {
    let [file] = arguments.programs.as_slice() else {
        return Err("usage: wasm-rustc-diff file SOURCE --left SIDE --right SIDE [--whole-directory] -- <rustc flags>"
            .to_string());
    };
    let file = fs::canonicalize(file).map_err(|error| format!("cannot find {file}: {error}"))?;
    let program = Program::plain(&file, arguments.rustc_flags.clone(), arguments.whole_directory)?;
    let directory = file.parent().ok_or_else(|| format!("{} is in no directory", file.display()))?;
    let target = program.target().ok_or("`--target` needs a value")?;
    let sources = Sources { directory: directory.to_path_buf(), target: target.to_string(), references: None };
    let scope =
        Scope { compared: compare::COMPARED_OF_A_PLAIN_FILE, not_compared: compare::NOT_COMPARED_OF_A_PLAIN_FILE };
    check(arguments, &sources, &[program], rust_version, &scope)
}

fn run() -> Result<bool, String> {
    let rust_version = match env::var("WASM_RUSTC_VERSION") {
        Ok(value) if !value.is_empty() => value,
        _ => detect_rustc_version()?,
    };
    let arguments = parse_arguments(&rust_version)?;
    fs::create_dir_all(&arguments.work)
        .map_err(|error| format!("cannot create {}: {error}", arguments.work.display()))?;
    if arguments.command == "file" {
        return check_file(&arguments, &rust_version);
    }
    let corpus = Corpus::new(&arguments.corpus);
    let programs = corpus.programs(&arguments.programs)?;
    match arguments.command.as_str() {
        "record" => record(&arguments, &corpus, &programs, &rust_version),
        "check" => {
            let scope = Scope { compared: compare::COMPARED, not_compared: compare::NOT_COMPARED };
            check(&arguments, &sources_of(&corpus, &rust_version), &programs, &rust_version, &scope)
        }
        other => Err(format!("unknown command `{other}`: use `record`, `check` or `file`")),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            eprintln!("wasm-rustc-diff: {error}");
            ExitCode::from(2)
        }
    }
}

fn detect_rustc_version() -> Result<String, String> {
    let output =
        Command::new("rustc").arg("-vV").output().map_err(|error| format!("cannot run `rustc -vV`: {error}"))?;
    if !output.status.success() {
        return Err(format!("`rustc -vV` exited with {}", output.status));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .find_map(|line| line.strip_prefix("release: "))
        .map(str::to_owned)
        .ok_or_else(|| "`rustc -vV` output missing `release:` line".to_owned())
}
