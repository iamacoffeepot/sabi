//! What one test case asks of a compiler, and whether the programs can be asked the same.
//!
//! A case is a test file, or one revision of it. `plan` turns its directives into the flags both sides
//! get, or into the reason the case cannot be compared. A reason is never a pass: the caller prints it
//! as a skip.

use crate::auxiliary;
use crate::directives::{self, Directive};

/// The target both sides compile for. The programs' library set is the official one for this target.
pub const TARGET: &str = "wasm32-unknown-unknown";
/// The target of the tests that are run: a program with `main` needs a target with a start function,
/// standard output and an exit status.
pub const RUN_TARGET: &str = "wasm32-wasip1";

/// Which tests a run takes, and what both sides compile them for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slice {
    /// Tests that are checked and never built: `TARGET`, both sides asked for a check (`--emit=metadata`), as
    /// upstream's test tool asks for a `check-pass` or `check-fail` test. Decided by the analyse program alone.
    FrontEnd,
    /// `run-pass` tests: `RUN_TARGET`, built by the whole graph, and the module run in Wasmtime.
    RunPass,
}

impl Slice {
    pub fn from_word(word: &str) -> Option<Self> {
        match word {
            "front-end" => Some(Self::FrontEnd),
            "run-pass" => Some(Self::RunPass),
            _ => None,
        }
    }

    pub fn target(self) -> &'static str {
        match self {
            Self::FrontEnd => TARGET,
            Self::RunPass => RUN_TARGET,
        }
    }

    /// Whether a case of this mode belongs to the slice.
    pub fn takes(self, mode: Mode) -> bool {
        match self {
            Self::FrontEnd => mode.is_front_end(),
            Self::RunPass => mode == Mode::RunPass,
        }
    }

    /// The reason a case of another mode is not compared in this slice.
    fn other_modes(self) -> &'static str {
        match self {
            Self::FrontEnd => "not-front-end",
            Self::RunPass => "not-run-pass",
        }
    }

    /// What `only-<word>` and `ignore-<word>` are compared with: the words that are true of the target.
    /// `nightly` is among them because both sides allow unstable features (`RUSTC_BOOTSTRAP=1` for native
    /// rustc, `unstable_features` in the options artifact), which is what makes a compiler act as a nightly one.
    fn true_of_the_target(self) -> &'static [&'static str] {
        match self {
            Self::FrontEnd => {
                &["wasm", "wasm32", "wasm32-bare", TARGET, "32bit", "cross-compile", "unknown", "nightly"]
            }
            Self::RunPass => &["wasm", "wasm32", "wasi", "wasip1", RUN_TARGET, "32bit", "cross-compile", "nightly"],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    CheckPass,
    CheckFail,
    BuildPass,
    BuildFail,
    RunPass,
    RunFail,
    RunCrash,
}

impl Mode {
    fn from_directive(name: &str) -> Option<Self> {
        let mode = match name {
            "check-pass" => Self::CheckPass,
            "check-fail" => Self::CheckFail,
            "build-pass" => Self::BuildPass,
            "build-fail" => Self::BuildFail,
            "run-pass" => Self::RunPass,
            "run-fail" => Self::RunFail,
            "run-crash" => Self::RunCrash,
            _ => return None,
        };
        Some(mode)
    }

    pub fn word(self) -> &'static str {
        match self {
            Self::CheckPass => "check-pass",
            Self::CheckFail => "check-fail",
            Self::BuildPass => "build-pass",
            Self::BuildFail => "build-fail",
            Self::RunPass => "run-pass",
            Self::RunFail => "run-fail",
            Self::RunCrash => "run-crash",
        }
    }

    /// Whether upstream's test tool only checks the case (`--emit metadata`, `runtest/ui.rs`): a `check-pass` or
    /// `check-fail` test, which the analyse program alone decides. Every other mode is built, and `build-fail`
    /// is checked first and then built.
    pub fn is_front_end(self) -> bool {
        matches!(self, Self::CheckPass | Self::CheckFail)
    }

    /// Whether the test says the compiler must accept the source.
    pub fn expects_success(self) -> bool {
        !matches!(self, Self::CheckFail | Self::BuildFail)
    }
}

/// Why a case is not compared. `why` is one word, the row of the table; `detail` names the directive or flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skip {
    pub why: &'static str,
    pub detail: String,
}

pub fn skip(why: &'static str, detail: impl Into<String>) -> Skip {
    Skip { why, detail: detail.into() }
}

/// A case that can be put to both sides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub mode: Mode,
    /// The rustc flags both sides get, in rustc's own vocabulary, each flag and its value as two words.
    pub flags: Vec<String>,
    /// Whether the test reads other files of its directory (`mod name;`, `include!`, `#[path]`).
    pub reads_its_directory: bool,
    /// Directive names this module does not know. They do not change the flags; they are printed so a
    /// directive that matters is noticed.
    pub unknown_directives: Vec<String>,
    /// The auxiliary crates to build before the test, in the order they are built, each once.
    pub auxiliaries: Vec<auxiliary::Auxiliary>,
    /// The auxiliaries the test is given with `--extern` (`aux-crate`, or `--extern NAME` in its flags).
    pub externs: Vec<auxiliary::Extern>,
    /// The variables `rustc-env` sets for the test's compile: native rustc's environment, and `wasm-rustc-pipe
    /// --env` (`Options.environment`) for the programs.
    pub environment: Vec<(String, String)>,
    /// `run-flags`: the arguments a built test is run with, after the module.
    pub run_arguments: Vec<String>,
    /// `exec-env` less `unset-exec-env`: the variables a built test is run with.
    pub run_environment: Vec<(String, String)>,
}

/// One case of a test file: its revision and what became of it.
pub struct Case {
    pub revision: Option<String>,
    pub mode: Mode,
    pub plan: Result<Plan, Skip>,
}

/// Directives that change what upstream's test tool checks or how it prints, and nothing a compiler is given.
/// Directives the match in `plan` carries to the compile or the run, so they are not reported as unknown.
const HANDLED_ABOVE: &[&str] = &[
    "aux-build",
    "aux-crate",
    "proc-macro",
    "rustc-env",
    "unset-rustc-env",
    "run-flags",
    "exec-env",
    "unset-exec-env",
];

const NO_EFFECT_ON_THE_COMPILER: &[&str] = &[
    "run-rustfix",
    "rustfix-only-machine-applicable",
    "error-pattern",
    "regex-error-pattern",
    "dont-require-annotations",
    "dont-check-compiler-stderr",
    "dont-check-compiler-stdout",
    "dont-check-failure-status",
    "known-bug",
    "reference",
    "no-prefer-dynamic",
    "stderr-per-bitwidth",
    "check-run-results",
    "failure-status",
    "run-flags",
    "exec-env",
    "unset-exec-env",
    "no-pass-override",
    "should-ice",
    "unused-revision-names",
    "forbid-output",
    "compare-output-by-lines",
    "check-stdout",
    "revisions",
    "no-auto-check-cfg",
    "edition",
    "compile-flags",
    "ignore-backends",
    "needs-backends",
    "needs-wasmtime",
    "needs-target-std",
    "needs-deterministic-layouts",
    "needs-run-enabled",
    "needs-rust-lld",
];

fn needs(name: &str, value: &str) -> Result<(), Skip> {
    let first_word = value.split_whitespace().next().unwrap_or("");
    let reason = match name {
        "needs-threads" => "needs-threads",
        "needs-subprocess" => "needs-a-process",
        "needs-unwind" => "needs-unwinding",
        "needs-llvm-components"
        | "needs-llvm-zstd"
        | "needs-enzyme"
        | "needs-offload"
        | "needs-profiler-runtime"
        | "needs-xray"
        | "min-llvm-version"
        | "min-system-llvm-version"
        | "max-llvm-major-version"
        | "exact-llvm-major-version" => "needs-llvm",
        "needs-asm-support" | "needs-dynamic-linking" | "needs-relocation-model-pic" | "needs-dlltool" => {
            "needs-another-target"
        }
        "needs-rustc-debug-assertions" | "needs-std-debug-assertions" => "needs-a-debug-build-of-rustc",
        "needs-target-has-atomic" => {
            let widths_the_target_has = ["8", "16", "32", "64", "ptr"];
            let all_present = value.split(',').all(|width| widths_the_target_has.contains(&width.trim()));
            if all_present {
                return Ok(());
            }
            "needs-another-target"
        }
        "needs-crate-type" => {
            let types_the_target_has = ["bin", "lib", "rlib", "cdylib", "staticlib"];
            let all_present = value.split(',').all(|crate_type| types_the_target_has.contains(&crate_type.trim()));
            if all_present {
                return Ok(());
            }
            "needs-another-target"
        }
        _ if name.starts_with("needs-sanitizer") => "needs-llvm",
        _ => "directive-not-evaluated",
    };
    Err(skip(reason, format!("{name} {first_word}").trim().to_string()))
}

/// The lower bound of an `//@ edition:` value: `2021`, `2018..`, `2015..2021`.
pub fn edition_of(value: &str) -> Result<String, Skip> {
    let lower = value.split("..").next().unwrap_or("").split_whitespace().next().unwrap_or("");
    if ["2015", "2018", "2021", "2024"].contains(&lower) {
        Ok(lower.to_string())
    } else {
        Err(skip("flag-not-carried", format!("edition {value}")))
    }
}

const SEPARATE_VALUE_FLAGS: &[&str] = &["-C", "-Z", "-A", "-W", "-D", "-F", "-l"];
/// Flags without a value that the options artifact (the fields of the frozen `rp.options.v3`) has a field for: rustc prints and stops.
const FLAGS_WITHOUT_A_VALUE: &[&str] = &["--version", "-V", "--verbose", "-v", "--help", "-h"];
const LONG_FLAGS_WITH_A_FIELD: &[&str] = &[
    "--crate-name",
    "--crate-type",
    "--edition",
    "--target",
    "--cfg",
    "--check-cfg",
    "--codegen",
    "--cap-lints",
    "--allow",
    "--warn",
    "--deny",
    "--forbid",
    "--force-warn",
    "--print",
    "--explain",
    // Not a field of `rp.options.v3`, but `wasm-rustc-pipe` carries it (`Options.emit`). A front-end case also gets
    // `--emit=metadata` after its own flags, so a test that asks for code (`--emit=link`) is lowered as upstream builds it.
    "--emit",
];

/// Splits a directive's flags as upstream's test tool does (`split_flags` in `compiletest/src/directives.rs`): on
/// white space, except that a part between single quotes is one word, kept whole and without its quotes.
pub fn split_flags(flags: &str) -> Vec<String> {
    flags
        .split('\'')
        .enumerate()
        .flat_map(|(index, part)| {
            if index % 2 == 1 {
                vec![part]
            } else {
                part.split_whitespace().collect()
            }
        })
        .map(str::to_string)
        .collect()
}

/// Rewrites a test's `compile-flags` into the spelling `wasm-rustc-pipe` reads (each flag and its value as two
/// words), and refuses a flag the options artifact (the fields of the frozen `rp.options.v3`) has no field for. Both sides get the rewritten words, so a
/// rewrite cannot make them differ; `-O` and `-g` are written as the `-C` options rustc defines them as.
pub fn normalise_flags(words: &[&str], target: &str) -> Result<Vec<String>, Skip> {
    let mut flags = Vec::new();
    let mut words = words.iter();
    while let Some(&word) = words.next() {
        if word.contains("{{") {
            return Err(skip("names-a-host-path", word));
        }
        if word == "-O" {
            flags.extend(["-C".to_string(), "opt-level=3".to_string()]);
            continue;
        }
        if word == "-g" {
            flags.extend(["-C".to_string(), "debuginfo=2".to_string()]);
            continue;
        }
        if FLAGS_WITHOUT_A_VALUE.contains(&word) {
            flags.push(word.to_string());
            continue;
        }
        let (name, attached) = if word.starts_with("--") {
            match word.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (word, None),
            }
        } else if word.len() > 2 && SEPARATE_VALUE_FLAGS.contains(&&word[..2]) {
            (&word[..2], Some(&word[2..]))
        } else {
            (word, None)
        };
        let has_a_field = LONG_FLAGS_WITH_A_FIELD.contains(&name) || SEPARATE_VALUE_FLAGS.contains(&name);
        if !has_a_field {
            return Err(skip("flag-not-carried", name));
        }
        let Some(value) = attached.or_else(|| words.next().copied()) else {
            return Err(skip("flag-not-carried", format!("{name} without a value")));
        };
        if name == "--target" && value != target {
            return Err(skip("needs-another-target", format!("--target {value}")));
        }
        let names_the_host = (name == "-C" || name == "--codegen")
            && ["linker=", "incremental=", "link-arg", "profile-"].iter().any(|prefix| value.starts_with(prefix));
        if names_the_host {
            return Err(skip("names-a-host-path", format!("-C {}", value.split('=').next().unwrap_or(value))));
        }
        flags.push(name.to_string());
        flags.push(value.to_string());
    }
    Ok(flags)
}

/// Splits `--extern NAME` (a name with no file and no modifiers) out of a test's flags.
fn take_bare_externs<'a>(words: &[&'a str]) -> (Vec<String>, Vec<&'a str>) {
    let mut names = Vec::new();
    let mut rest = Vec::new();
    let mut words = words.iter().copied().peekable();
    while let Some(word) = words.next() {
        let value = match word {
            "--extern" => words.peek().copied(),
            _ => word.strip_prefix("--extern="),
        };
        let bare = value.filter(|value| !value.contains('=') && !value.contains(':'));
        match bare {
            Some(name) => {
                if word == "--extern" {
                    words.next();
                }
                names.push(name.to_string());
            }
            None => rest.push(word),
        }
    }
    (names, rest)
}

/// The value of a crate-level `#![<name> = "<value>"]` attribute in the source, if it is written plainly.
pub fn crate_attribute(text: &str, name: &str) -> Option<String> {
    let opening = format!("#![{name}");
    let start = text.find(&opening)?;
    let rest = text[start + opening.len()..].trim_start().strip_prefix('=')?.trim_start();
    let value = rest.strip_prefix('"')?.split('"').next()?;
    Some(value.to_string())
}

pub fn has_flag(flags: &[String], name: &str) -> bool {
    flags.iter().any(|flag| flag == name)
}

/// Whether the source asks for another file by a path the compiler resolves beside it.
fn reads_other_files(text: &str) -> bool {
    let declares_a_file_module = text.lines().any(|line| {
        let line = line.trim();
        let after_visibility = line.strip_prefix("pub ").unwrap_or(line);
        after_visibility.starts_with("mod ") && line.ends_with(';')
    });
    declares_a_file_module
        || text.contains("include!")
        || text.contains("include_str!")
        || text.contains("include_bytes!")
        || text.contains("[path")
}

/// The crate name rustc would take from the file name.
pub fn crate_name_from_file(file_name: &str) -> String {
    file_name.strip_suffix(".rs").unwrap_or(file_name).replace('-', "_")
}

#[allow(clippy::too_many_arguments)] // the case's parts, each used once
#[allow(clippy::too_many_lines, reason = "ported whole from the frozen runner; split when it next changes")]
fn plan_revision(
    directives: &[Directive],
    all_revisions: &[Option<String>],
    revision: Option<&str>,
    file_name: &str,
    text: &str,
    mode: Mode,
    slice: Slice,
    read_auxiliary: &dyn Fn(&str) -> Option<String>,
) -> Result<Plan, Skip> {
    let active = |directive: &&Directive| directive.revision.is_none() || directive.revision.as_deref() == revision;
    let mut unknown_directives = Vec::new();
    let mut test_flags: Vec<String> = Vec::new();
    let mut edition = None;
    let mut adds_check_cfg = true;
    let mut wanted = Vec::new();
    let mut environment = Vec::new();
    let mut run_arguments = Vec::new();
    let mut run_environment = Vec::new();
    let mut adds_minicore = false;
    let mut minicore_flags: Vec<String> = Vec::new();

    for directive in directives.iter().filter(active) {
        let name = directive.name.as_str();
        if Mode::from_directive(name).is_some() {
            continue;
        }
        match name {
            "ignore-test" | "ignore-auxiliary" | "should-fail" => return Err(skip("not-a-test", name)),
            "aux-build" | "aux-crate" | "proc-macro" => {
                wanted.push(auxiliary::Wanted::from_directive(name, &directive.value));
            }
            "add-minicore" => adds_minicore = true,
            "minicore-compile-flags" => minicore_flags.extend(split_flags(&directive.value)),
            "aux-bin" | "aux-codegen-backend" | "build-aux-docs" => {
                return Err(skip("needs-an-auxiliary-crate", name));
            }
            // Both sides run with an empty environment, so a variable to unset is already absent, except
            // `RUSTC_BOOTSTRAP`, which the runner sets for native rustc as the programs' unstable switch.
            "rustc-env" | "unset-rustc-env" if directive.value.trim().starts_with("RUSTC_BOOTSTRAP") => {
                return Err(skip("needs-an-environment", format!("{name} RUSTC_BOOTSTRAP")));
            }
            "rustc-env" => match variable_of(&directive.value) {
                Some(variable) => environment.push(variable),
                None => return Err(skip("needs-an-environment", format!("{name} {}", directive.value.trim()))),
            },
            "unset-rustc-env" => environment.retain(|(variable, _)| variable != directive.value.trim()),
            // What a built test is run with: its arguments after the module, its variables in Wasmtime's
            // environment, which is otherwise empty.
            "run-flags" if slice == Slice::RunPass => run_arguments.extend(split_flags(&directive.value)),
            "exec-env" if slice == Slice::RunPass => match variable_of(&directive.value) {
                Some(variable) => run_environment.push(variable),
                None => return Err(skip("run-directive-not-carried", format!("{name} {}", directive.value.trim()))),
            },
            "unset-exec-env" if slice == Slice::RunPass => {
                run_environment.retain(|(variable, _)| variable != directive.value.trim());
            }
            "incremental" => return Err(skip("needs-incremental-state", name)),
            "force-host" => return Err(skip("needs-another-target", name)),
            "doc-flags" | "pp-exact" | "test-mir-pass" | "filecheck-flags" | "llvm-cov-flags" => {
                return Err(skip("directive-not-evaluated", name));
            }
            "compile-flags" => test_flags.extend(split_flags(&directive.value)),
            "edition" => edition = Some(edition_of(&directive.value)?),
            "no-auto-check-cfg" => adds_check_cfg = false,
            _ => {}
        }
        if let Some(word) = name.strip_prefix("only-") {
            if !slice.true_of_the_target().contains(&word) {
                return Err(skip("needs-another-target", name));
            }
        } else if let Some(word) = name.strip_prefix("ignore-") {
            if slice.true_of_the_target().contains(&word) {
                return Err(skip("needs-another-target", name));
            }
        } else if name.starts_with("needs-") || name.contains("llvm-") {
            if !NO_EFFECT_ON_THE_COMPILER.contains(&name) {
                needs(name, &directive.value)?;
            }
        } else if !NO_EFFECT_ON_THE_COMPILER.contains(&name)
            && !HANDLED_ABOVE.contains(&name)
            && !name.starts_with("normalize-")
        {
            unknown_directives.push(name.to_string());
        }
    }

    let test_flags: Vec<&str> = test_flags.iter().map(String::as_str).collect();
    let (flag_externs, test_flags) = take_bare_externs(&test_flags);
    let test_flags = normalise_flags(&test_flags, slice.target())?;
    let mut crate_types = Vec::new();
    if !has_flag(&test_flags, "--crate-type") {
        let crate_type = crate_attribute(text, "crate_type").unwrap_or_else(|| "bin".to_string());
        if !["bin", "lib", "rlib", "cdylib", "staticlib"].contains(&crate_type.as_str()) {
            return Err(skip("needs-another-target", format!("crate_type {crate_type}")));
        }
        if slice == Slice::RunPass && crate_type != "bin" {
            return Err(skip("not-a-command", format!("crate_type {crate_type}")));
        }
        crate_types.push(crate_type);
    }
    // `minicore` (`tests/auxiliary/minicore.rs`) is built with the test's own flags, then `--crate-type rlib
    // -C panic=abort` and the `minicore-compile-flags` (`build_minicore` in upstream's runtest.rs), after the
    // other auxiliaries, and given to the test as `--extern minicore`.
    let minicore = if adds_minicore {
        let mut own_flags = test_flags.clone();
        own_flags.extend(["--crate-type", "rlib", "-C", "panic=abort"].map(str::to_string));
        let minicore_flags: Vec<&str> = minicore_flags.iter().map(String::as_str).collect();
        own_flags.extend(normalise_flags(&minicore_flags, slice.target())?);
        let flags = assemble(Assembly {
            own_flags,
            edition: edition.clone(),
            crate_types: Vec::new(),
            file_name: auxiliary::MINICORE_FILE,
            text: "",
            revision,
            revisions: all_revisions,
            adds_check_cfg,
            allows_unused: true,
            slice,
        });
        Some(auxiliary::minicore(flags))
    } else {
        None
    };
    let flags = assemble(Assembly {
        own_flags: test_flags,
        edition,
        crate_types,
        file_name,
        text,
        revision,
        revisions: all_revisions,
        adds_check_cfg,
        allows_unused: mode != Mode::RunPass,
        slice,
    });
    let (mut auxiliaries, mut externs) = auxiliary::plan(&wanted, revision, slice, read_auxiliary)?;
    if let Some(minicore) = minicore {
        externs.push(auxiliary::Extern { name: minicore.crate_name.clone(), crate_name: minicore.crate_name.clone() });
        auxiliaries.push(minicore);
    }
    // `--extern NAME` with no file puts a crate the test searches for into its extern prelude. Natively the
    // file is then found among the auxiliaries; both sides are given the auxiliary of that crate name, so a
    // name no auxiliary has stays a flag the programs are not given.
    for name in flag_externs {
        let is_an_auxiliary = auxiliaries.iter().any(|auxiliary| auxiliary.crate_name == name);
        if !is_an_auxiliary {
            return Err(skip("flag-not-carried", format!("--extern {name}")));
        }
        let already_given = externs.iter().any(|given| given.name == name);
        if !already_given {
            externs.push(auxiliary::Extern { crate_name: name.clone(), name });
        }
    }

    Ok(Plan {
        mode,
        flags,
        reads_its_directory: reads_other_files(text),
        unknown_directives,
        auxiliaries,
        externs,
        environment,
        run_arguments,
        run_environment,
    })
}

/// `NAME=VALUE` of `rustc-env` and `exec-env` as upstream's test tool reads it (the directive trimmed): the name trimmed, the value
/// as written (`compiletest/src/directives.rs`, `parse_env`).
fn variable_of(value: &str) -> Option<(String, String)> {
    let (name, value) = value.trim().split_once('=')?;
    Some((name.trim().to_string(), value.to_string()))
}

/// What a crate's command line is made of, for `assemble`.
pub struct Assembly<'a> {
    /// The crate's own `compile-flags`, normalised.
    pub own_flags: Vec<String>,
    pub edition: Option<String>,
    /// The `--crate-type` values to add; empty when the crate's own flags give one, or when rustc is to
    /// read the source's attribute (an auxiliary with `no-prefer-dynamic`).
    pub crate_types: Vec<String>,
    pub file_name: &'a str,
    pub text: &'a str,
    /// The revision of the test being run; an auxiliary is built with the test's revision as a cfg.
    pub revision: Option<&'a str>,
    /// The revisions the crate's own file declares, for `--check-cfg`.
    pub revisions: &'a [Option<String>],
    pub adds_check_cfg: bool,
    /// Whether `-A unused -W unused_attributes` is given: for a test that is not run, never for an auxiliary.
    pub allows_unused: bool,
    pub slice: Slice,
}

/// The flags upstream's test tool gives a crate (`make_compile_args` and `set_revision_flags` in
/// `src/tools/compiletest/src/runtest.rs`), with the crate's own flags last.
pub fn assemble(crate_flags: Assembly<'_>) -> Vec<String> {
    let own = &crate_flags.own_flags;
    let mut flags: Vec<String> = Vec::new();
    let mut push = |words: &[&str]| flags.extend(words.iter().map(ToString::to_string));
    if !has_flag(own, "--edition") {
        push(&["--edition", crate_flags.edition.as_deref().unwrap_or("2015")]);
    }
    for crate_type in &crate_flags.crate_types {
        push(&["--crate-type", crate_type]);
    }
    if !has_flag(own, "--crate-name") {
        let crate_name = crate_attribute(crate_flags.text, "crate_name")
            .unwrap_or_else(|| crate_name_from_file(crate_flags.file_name));
        push(&["--crate-name", &crate_name]);
    }
    if !has_flag(own, "--target") {
        push(&["--target", crate_flags.slice.target()]);
    }
    // Upstream's test tool writes a revision's name in lower case with `_` for `-`, so that it is a valid cfg.
    let as_cfg = |revision: &str| revision.to_lowercase().replace('-', "_");
    if let Some(revision) = crate_flags.revision {
        let name = as_cfg(revision);
        let already_given = own.windows(2).any(|pair| pair[0] == "--cfg" && pair[1] == name);
        if !already_given {
            push(&["--cfg", &name]);
        }
    }
    if crate_flags.adds_check_cfg {
        let mut names = String::from("cfg(test,FALSE");
        for name in crate_flags.revisions.iter().flatten() {
            names.push(',');
            names.push_str(&as_cfg(name));
        }
        names.push(')');
        push(&["--check-cfg", &names]);
    }
    // What upstream's test tool gives every ui test (`src/tools/compiletest/src/runtest.rs`), as far as
    // the options artifact (the fields of the frozen `rp.options.v3`) carries it: a test's expected diagnostics assume these.
    push(&[
        "-C",
        "codegen-units=1",
        "-Z",
        "ui-testing",
        "-Z",
        "deduplicate-diagnostics=no",
        "-Z",
        "write-long-types-to-disk=no",
        "-C",
        "strip=debuginfo",
    ]);
    if crate_flags.allows_unused {
        push(&["-A", "unused", "-W", "unused_attributes"]);
    }
    push(&["-A", "internal_features", "-A", "incomplete_features", "-A", "unused_parens", "-A", "unused_braces"]);
    flags.extend(crate_flags.own_flags);
    flags
}

/// Every case of one test file. A case of a mode the slice does not take is a skip.
/// `read_auxiliary` gives the text of a file of the test's `auxiliary/` directory, by its path there.
pub fn cases(file_name: &str, text: &str, slice: Slice, read_auxiliary: &dyn Fn(&str) -> Option<String>) -> Vec<Case> {
    let directives = directives::parse(text);
    let all_revisions = directives::revisions(&directives);
    let mut cases = Vec::new();
    for revision in &all_revisions {
        let revision_name = revision.as_deref();
        let mode = directives
            .iter()
            .filter(|directive| directive.revision.is_none() || directive.revision.as_deref() == revision_name)
            .filter_map(|directive| Mode::from_directive(&directive.name))
            .next_back()
            .unwrap_or(Mode::CheckFail);
        let plan = if slice.takes(mode) {
            plan_revision(&directives, &all_revisions, revision_name, file_name, text, mode, slice, read_auxiliary)
        } else {
            Err(skip(slice.other_modes(), mode.word()))
        };
        cases.push(Case { revision: revision.clone(), mode, plan });
    }
    cases
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    /// Catches the frozen runner's whitespace split, which gave both compilers `'cfg(crate)'` with its quotes, a
    /// command line no upstream test uses.
    #[test]
    fn quoted_flags_are_one_word_without_their_quotes() {
        assert_eq!(
            split_flags("--cfg 'cfg(a, b)' -Zui-testing  '' --check-cfg='cfg(x)'"),
            ["--cfg", "cfg(a, b)", "-Zui-testing", "", "--check-cfg=", "cfg(x)"]
        );
    }

    use super::*;

    /// Catches a run-pass test being compiled for the target without a start function, or a test that
    /// excludes WASI being run, or a checked test slipping into the run slice.
    #[test]
    fn the_run_slice_takes_run_pass_tests_for_the_wasi_target() {
        let run = cases("t.rs", "//@ run-pass\nfn main() {}\n", Slice::RunPass, &|_| None).remove(0).plan.unwrap();
        assert!(run.flags.join(" ").contains("--target wasm32-wasip1"));
        let excluded = cases("t.rs", "//@ run-pass\n//@ ignore-wasi\nfn main() {}\n", Slice::RunPass, &|_| None)
            .remove(0)
            .plan
            .unwrap_err();
        assert_eq!(excluded.why, "needs-another-target");
        let checked =
            cases("t.rs", "//@ check-pass\nfn main() {}\n", Slice::RunPass, &|_| None).remove(0).plan.unwrap_err();
        assert_eq!(checked.why, "not-run-pass");
        let front =
            cases("t.rs", "//@ run-pass\nfn main() {}\n", Slice::FrontEnd, &|_| None).remove(0).plan.unwrap_err();
        assert_eq!(front.why, "not-front-end");
    }

    /// Catches a test whose mode needs code generation being only checked (`--emit=metadata`) in the front end,
    /// which would hide what only code generation finds: upstream builds `build-pass` and `build-fail` tests.
    #[test]
    fn the_front_end_checks_only_tests_upstream_checks() {
        let plan_of = |header: &str| {
            let text = format!("//@ {header}\nfn main() {{}}\n");
            cases("t.rs", &text, Slice::FrontEnd, &|_| None).remove(0).plan
        };
        for header in ["check-pass", "check-fail"] {
            assert!(plan_of(header).is_ok(), "{header}");
        }
        for header in ["build-pass", "build-fail"] {
            assert_eq!(plan_of(header).unwrap_err().why, "not-front-end", "{header}");
        }
    }

    /// Catches a built test run without the arguments and variables it expects, a variable named with the
    /// spaces around `=` (` FOO ` is not `FOO`), or one a revision unsets still being given.
    #[test]
    fn run_flags_and_exec_env_reach_the_run_per_revision() {
        let text = "//@ revisions: set unset\n//@ run-pass\n//@ run-flags: --a b\n//@ exec-env:  NAME  = value\n\
                    //@[unset] unset-exec-env: NAME\n//@ rustc-env: COMPILE = x\n//@[unset] unset-rustc-env: COMPILE\nfn main() {}\n";
        let mut found = cases("t.rs", text, Slice::RunPass, &|_| None);
        let unset = found.remove(1).plan.unwrap();
        let set = found.remove(0).plan.unwrap();
        assert_eq!(set.run_arguments, ["--a", "b"]);
        assert_eq!(set.run_environment, [("NAME".to_string(), " value".to_string())]);
        assert_eq!(set.environment, [("COMPILE".to_string(), " x".to_string())]);
        assert!(unset.run_environment.is_empty() && unset.environment.is_empty());
    }

    fn only_plan(text: &str) -> Result<Plan, Skip> {
        cases("some-test.rs", text, Slice::FrontEnd, &|_| None).remove(0).plan
    }

    /// Catches the attached spellings (`-Zx`, `-Dx`, `--cfg=x`) reaching `wasm-rustc-pipe`, which reads only the
    /// separated ones and would refuse the test.
    #[test]
    fn attached_flags_are_separated() {
        let flags = normalise_flags(
            &["-Znext-solver", "-Dwarnings", "--cfg=a", "-O", "-C", "debuginfo=1", "--emit=mir,link"],
            TARGET,
        )
        .unwrap();
        assert_eq!(
            flags,
            [
                "-Z",
                "next-solver",
                "-D",
                "warnings",
                "--cfg",
                "a",
                "-C",
                "opt-level=3",
                "-C",
                "debuginfo=1",
                "--emit",
                "mir,link"
            ]
        );
    }

    /// Catches a flag the options artifact cannot carry being dropped, which would compile another crate
    /// than native rustc was asked for.
    #[test]
    fn a_flag_without_a_field_is_a_skip_naming_it() {
        let refused = normalise_flags(&["--error-format=human", "-Zx"], TARGET).unwrap_err();
        assert_eq!((refused.why, refused.detail.as_str()), ("flag-not-carried", "--error-format"));
        let other_target = normalise_flags(&["--target", "x86_64-unknown-linux-gnu"], TARGET).unwrap_err();
        assert_eq!(other_target.why, "needs-another-target");
    }

    /// Catches a test for another platform being compared as if it applied.
    #[test]
    fn target_conditions_are_evaluated_for_the_target() {
        assert_eq!(only_plan("//@ only-x86_64\nfn main() {}").unwrap_err().why, "needs-another-target");
        assert_eq!(only_plan("//@ ignore-wasm32\nfn main() {}").unwrap_err().why, "needs-another-target");
        assert!(only_plan("//@ ignore-windows\n//@ only-wasm32\nfn main() {}").is_ok());
        assert_eq!(only_plan("//@ needs-threads\nfn main() {}").unwrap_err().why, "needs-threads");
        assert_eq!(only_plan("//@ aux-bin:a.rs\nfn main() {}").unwrap_err().why, "needs-an-auxiliary-crate");
    }

    /// Catches the crate type and name of the source being overridden by the defaults, which makes a
    /// library test fail on both sides for want of `main` and so pass for the wrong reason.
    #[test]
    fn crate_attributes_of_the_source_become_flags() {
        let plan =
            only_plan("//@ check-pass\n//@ edition: 2018..\n#![crate_type = \"lib\"]\n#![crate_name=\"other\"]\n")
                .unwrap();
        let text = plan.flags.join(" ");
        assert!(text.starts_with("--edition 2018 --crate-type lib --crate-name other --target wasm32-unknown-unknown"));
        assert!(text.contains("--check-cfg cfg(test,FALSE)"));
        assert_eq!(plan.mode, Mode::CheckPass);
    }

    /// Catches a revision's own mode and flags leaking into its sibling.
    #[test]
    fn each_revision_is_its_own_case() {
        let text = "//@ revisions: a b\n//@[a] check-pass\n//@[b] compile-flags: -Zb\nfn main() {}";
        let both = cases("t.rs", text, Slice::FrontEnd, &|_| None);
        assert_eq!(both[0].mode, Mode::CheckPass);
        assert_eq!(both[1].mode, Mode::CheckFail);
        let b = both[1].plan.as_ref().unwrap().flags.join(" ");
        assert!(b.contains("--cfg b") && b.contains("--check-cfg cfg(test,FALSE,a,b)") && b.ends_with("-Z b"));
        assert!(!both[0].plan.as_ref().unwrap().flags.join(" ").contains("-Z b"));
    }

    /// Catches a revision named `legacy-ok` being passed as `--cfg legacy-ok`, which rustc refuses on both
    /// sides, so the case would compare two refusals of the runner's own flag.
    #[test]
    fn a_revision_name_is_written_as_a_valid_cfg() {
        let text = "//@ revisions: legacy-ok\n//@ check-pass\nfn main() {}";
        let flags = cases("t.rs", text, Slice::FrontEnd, &|_| None)[0].plan.as_ref().unwrap().flags.join(" ");
        assert!(flags.contains("--cfg legacy_ok --check-cfg cfg(test,FALSE,legacy_ok)"));
    }
}
