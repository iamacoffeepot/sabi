//! `wasm-rustc-pipe`: runs the whole graph for one crate through `wasm-rustc-run`: analyse, emit per unit, link.
//!
//! ```text
//! wasm-rustc-pipe compile --programs FILE --source DIR --root PATH [--libraries DIGEST] [--extern [EXTERN=]CRATE[@DIGEST]]... [--store DIR]
//!                 [--twice | --fresh] [--allow-unstable-features] [--scratch DIR] [--stop-after analyse]
//!                 [--native-library NAME=FILE]... [--env NAME=VALUE]... [--proc-macro NAME=METADATA,PROGRAM]...
//!                 [--start-object FILE]... [--archive NAME=FILE]...
//!                 [--out-module FILE] [--out-diagnostics FILE] [--out-link-diagnostics FILE]
//!                 [--out-standard-output FILE] [--out-standard-error FILE] [--out-objects DIR]
//!                 [--out-outputs DIR]
//!                 -- <rustc flags>
//! ```
//!
//! `--programs` names a file of `analyse=<digest>`, `emit=<digest>`, `link=<digest>` lines: the program
//! modules, already in the store. `--source` is a directory imported as the crate's `SourceTree`, and
//! `--root` the crate's root file inside it. The rustc flags after `--` become the `Options` artifact;
//! a flag `Options` cannot carry is refused. `--libraries` is the digest of a `LibrarySet` artifact
//! (default: the `libraries=` line of the programs file, else the empty set). `--twice` runs every program twice and fails if a result differs.
//! `WASM_RUSTC_FRESH` set and not empty in `wasm-rustc-pipe`'s environment does what `--fresh` does, for a timing whose `wasm-rustc-pipe`
//! command lines another script writes (team macro's `pipeline-crates` under `corpus/bin/tree --times`).
//! `--allow-unstable-features` is what `RUSTC_BOOTSTRAP=1` is to native rustc, and `--env NAME=VALUE` gives
//! one variable of the compile-time environment (`Options.environment`: all that `env!` and `option_env!` see).
//!
//! A programs file may say `analyse-native=<command>` in place of `analyse=<digest>`: analyse is then a
//! native command run outside the runner (`native.rs`), its `ran` line says `how=native-outside-runner`,
//! and `--scratch` names the directory its run directories are made in.
//!
//! What `--emit` and a crate's types make of it (`request.rs`, `crate_end`, the rule of native rustc, over the
//! `--emit` kinds and the types analyse resolved, so a `#![crate_type]` attribute counts and `--crate-type` may be
//! left out). `--emit` first: with no kind that needs code (only `metadata`, `dep-info`, `mir`) the crate ends
//! after analyse, `analysed units=0 ...`, except a `lib` or `rlib` asked for `metadata` (a check, what `cargo check`
//! passes for a dependency): native rustc writes its `.rmeta`, so its metadata alone joins the libraries it was
//! compiled against, `packed library-set=<digest> objects=0 code=metadata ...`. A crate checked against that set
//! may use it; one that would link it is refused by rustc itself, as natively ("required to be available in rlib
//! format"), because analyse shows rustc such a library as an `.rmeta` file. With code and no `link` (`obj`, beside `metadata` or not) every unit is
//! emitted and nothing is linked or packed, whatever the types, as native rustc writes the objects and calls no
//! linker: the line is `emitted objects=<count> ...`. `asm`, `llvm-ir`, `llvm-bc` and `thin-link-bitcode` are
//! refused on the command line, naming the kind: no program writes them. With `link` (or no `--emit`, rustc's
//! default) the types decide: a `bin` or a `cdylib` is linked; a `lib` or
//! `rlib` that is neither is packed and never linked, as native rustc writes an `.rlib` and calls no linker;
//! a crate of only other types (`proc-macro`, `dylib`, `staticlib`) ends when its units are emitted, with the
//! line `emitted objects=<count> ...`, because the pipeline has no rule that links it.
//!
//! Several crates: when the units of a library crate are
//! emitted it joins the libraries it was compiled against, and its line is `packed library-set=<digest>
//! objects=<count> ...`: the digest of a `LibrarySet` that holds those libraries and this crate (with its
//! source, so that a later crate's diagnostics can quote it). A crate that uses it is compiled with
//! `--libraries <that digest> --extern <name>`: `--extern NAME` marks the library whose crate name is NAME
//! as a direct dependency (the `--extern NAME=<file>` of native rustc; a library without the mark is found
//! only through another library, as with `-L dependency=`), and `--extern EXTERN=CRATE` marks the library
//! whose crate name is CRATE under the name EXTERN, modifiers included (`--extern priv:shared=shared`).
//! `CRATE@DIGEST` picks, of two libraries of one crate name, the one whose metadata's digest begins with DIGEST
//! (eight hexadecimal digits or more): `wasm32-wasip1`'s own library set holds `std`'s `memchr` and `hashbrown`,
//! and a crate of the same name compiled beside them is told apart only so.
//!
//! `wasm-rustc-pipe libraries <digest> [--store DIR]` prints `libraries digest=<digest> count=<n> with-source=<n>`:
//! how many libraries of a `LibrarySet` carry their source text. A comparison with native rustc needs it,
//! because a diagnostic that points into a library quotes the library's text only when it has the source,
//! and native rustc must then be given the source too (`contracts/README.md`, "Diagnostics").
//!
//! Native libraries (`natives.rs`): `--native-library NAME=FILE` gives the build the library a crate
//! names as `NAME` (`#[link(name = "NAME")]`, `-l NAME`), from the `ar` archive FILE; it stands where a
//! `-L` directory holding `libNAME.a` stands natively. A name a linked crate gives is handed to link with
//! its objects, or as a missing name the link program fails on. A library crate that names a `static`
//! library takes its objects into the packed library; when the build was not given it the crate ends
//! `pack-failed`, with rustc's own error after analyse's diagnostics, and nothing is packed.
//!
//! What every link of a target takes, whatever the crate names: `--start-object FILE` (linked whole, named
//! by its file name) and `--archive NAME=FILE` (an `ar` archive whose members are taken as needed), in the
//! order given, start objects first. Native rustc adds these to the linker command itself; a `bin` for
//! `wasm32-wasip1` needs `--start-object <self-contained>/crt1-command.o`, where `<self-contained>` is the
//! toolchain's `lib/rustlib/wasm32-wasip1/lib/self-contained`, and the C library as the name `std`'s `libc`
//! crate gives it: `--native-library c=<self-contained>/libc.a` (the driver reports `-l c` for the crate since
//! analyse-lower's 9de5c04; `--archive c=...` does not answer a name, and the link fails `unable to find
//! library -lc`, team macro's finding).
//!
//! `--proc-macro NAME=METADATA,PROGRAM` adds a proc macro library to the libraries of the compile: the crate
//! `NAME`, its metadata from the file `METADATA` (what analyse wrote for the macro crate) and its macro program,
//! the `rp.module` artifact of digest `PROGRAM` already in the store. As for any library, `--extern NAME`
//! makes it a direct dependency.
//!
//! `--stop-after analyse` runs analyse and nothing after it: the crate's line is `analysed units=<count> ...`
//! when it compiled (what `rustc --emit=metadata` answers: does it compile, and what does it say), and
//! `analyse-failed ...` as always when it did not. The programs file still names emit and link.
//!
//! Prints `input kind=... source=... options=... libraries=... digest=<the analyse input>` before anything
//! runs (a run that is stopped from outside has left that much: the program's kept output is found by the
//! input's digest), then one `ran` line per program run (`wall_millis=`, and `memory_bytes=`: the linear memory
//! the module had grown to when it ended, 0 for a run that ran no module), then `emit-elapsed millis=<n>` (the wall time
//! emit took, from the first emit run of each batch to the last: the runs' own `wall_millis` add up to more when
//! they ran in parallel), then one line for the crate, status first:
//! `linked module=<digest> ...`, `packed ...`, `emitted ...`, `analysed ...`, `analyse-failed ...`,
//! `stopped ...` (rustc printed and stopped: `--version`, `--print`), `pack-failed ...`,
//! `emit-refused ...` or `link-failed ...`. Each is a result: exit status 0 for all of them. `emit-refused` follows one `refused` line per thing emit could
//! not lower; native rustc has no such outcome, so a comparison must treat it as "not compared". A fault of a run prints `FAULT ...` and exits 3; a bad command line
//! exits 2. `--out-module` receives the `.wasm` bytes, `--out-diagnostics` the crate's diagnostics, one
//! JSON object per line, and `--out-link-diagnostics` the lines among them that the link program wrote
//! (a comparison with native rustc cannot compare a linker's wording, so it must know which they are).
//! `--out-standard-output` receives what the crate printed on standard output (analyse's text, then
//! link's: what `rustc --version` or `--print` answers) and `--out-standard-error` analyse's other text.
//! `--out-objects DIR`, for a crate that ends `emitted` (a `proc-macro` crate, or `--emit=obj`), writes each unit's object as
//! `DIR/<unit name>.o` and the file `DIR/units`, those file names one per line in the order analyse listed
//! the units. The unit names are rustc's codegen unit names, so the allocator shim is the one whose name has
//! no `-cgu.<n>` (`<crate>.<hash>-cgu.<n>` are the crate's code). For any other end `DIR` is left empty.
//! `--out-outputs DIR` receives the files the compiler wrote into its output directory, at their names below
//! it (`demo.d`, `mir_dump/...`: `AnalyseResult.outputs`), whatever the crate's end; `DIR` is emptied first.

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "CLI binary prints to stdout/stderr")]

mod graph;
mod native;
mod natives;
mod reactor;
mod request;
mod rules;
mod summary;

use std::env;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use wasm_rustc_contracts::{
    AnalyseInput, CrateMetadata, Kind, Library, LibraryCode, LibrarySet, Module, Object, Ref, UnstableFeatures,
};
use wasm_rustc_digest::Digest;
use wasm_rustc_run::Mode;
use wasm_rustc_store::Store;

use natives::Available;
use reactor::{Ends, Finished, How, Packing, PipeError, Reactor, Report};
use rules::Programs;

struct Arguments {
    programs: PathBuf,
    source: PathBuf,
    root: String,
    libraries: Option<String>,
    externs: Vec<String>,
    /// Each `--proc-macro NAME=METADATA,PROGRAM`, as given.
    proc_macros: Vec<String>,
    /// Each `--native-library NAME=FILE`, as given.
    native_libraries: Vec<String>,
    /// Each `--env NAME=VALUE`, as given.
    environment: Vec<String>,
    /// Each `--start-object FILE`, as given.
    start_objects: Vec<String>,
    /// Each `--archive NAME=FILE`, as given.
    archives: Vec<String>,
    store: Option<PathBuf>,
    scratch: Option<PathBuf>,
    mode: Mode,
    unstable_features: UnstableFeatures,
    out_module: Option<PathBuf>,
    out_diagnostics: Option<PathBuf>,
    out_link_diagnostics: Option<PathBuf>,
    out_standard_output: Option<PathBuf>,
    out_standard_error: Option<PathBuf>,
    out_objects: Option<PathBuf>,
    out_outputs: Option<PathBuf>,
    analyse_alone: bool,
    rustc_flags: Vec<String>,
}

fn parse_arguments() -> Result<Arguments, String> {
    let mut words = env::args().skip(1);
    let command = words.next().unwrap_or_default();
    if command != "compile" {
        return Err(
            "usage: wasm-rustc-pipe compile ...; see the top of harness/wasm-rustc-pipe/src/main.rs".to_string()
        );
    }
    let mut programs = None;
    let mut source = None;
    let mut root = None;
    let mut arguments = Arguments {
        programs: PathBuf::new(),
        source: PathBuf::new(),
        root: String::new(),
        libraries: None,
        externs: Vec::new(),
        proc_macros: Vec::new(),
        native_libraries: Vec::new(),
        environment: Vec::new(),
        start_objects: Vec::new(),
        archives: Vec::new(),
        store: None,
        scratch: None,
        mode: default_mode(),
        unstable_features: UnstableFeatures::Stable,
        out_module: None,
        out_diagnostics: None,
        out_link_diagnostics: None,
        out_standard_output: None,
        out_standard_error: None,
        out_objects: None,
        out_outputs: None,
        analyse_alone: false,
        rustc_flags: Vec::new(),
    };
    while let Some(word) = words.next() {
        let mut value = |flag: &str| words.next().ok_or_else(|| format!("{flag} needs a value"));
        match word.as_str() {
            "--programs" => programs = Some(PathBuf::from(value("--programs")?)),
            "--source" => source = Some(PathBuf::from(value("--source")?)),
            "--root" => root = Some(value("--root")?),
            "--libraries" => arguments.libraries = Some(value("--libraries")?),
            "--extern" => arguments.externs.push(value("--extern")?),
            "--proc-macro" => arguments.proc_macros.push(value("--proc-macro")?),
            "--native-library" => arguments.native_libraries.push(value("--native-library")?),
            "--env" => arguments.environment.push(value("--env")?),
            "--start-object" => arguments.start_objects.push(value("--start-object")?),
            "--archive" => arguments.archives.push(value("--archive")?),
            "--store" => arguments.store = Some(PathBuf::from(value("--store")?)),
            "--scratch" => arguments.scratch = Some(PathBuf::from(value("--scratch")?)),
            "--twice" => arguments.mode = Mode::Twice,
            "--fresh" => arguments.mode = Mode::Fresh,
            "--allow-unstable-features" => arguments.unstable_features = UnstableFeatures::Allow,
            "--stop-after" => match value("--stop-after")?.as_str() {
                "analyse" => arguments.analyse_alone = true,
                other => return Err(format!("--stop-after takes `analyse`, not `{other}`")),
            },
            "--out-module" => arguments.out_module = Some(PathBuf::from(value("--out-module")?)),
            "--out-diagnostics" => arguments.out_diagnostics = Some(PathBuf::from(value("--out-diagnostics")?)),
            "--out-link-diagnostics" => {
                arguments.out_link_diagnostics = Some(PathBuf::from(value("--out-link-diagnostics")?));
            }
            "--out-standard-output" => {
                arguments.out_standard_output = Some(PathBuf::from(value("--out-standard-output")?));
            }
            "--out-standard-error" => {
                arguments.out_standard_error = Some(PathBuf::from(value("--out-standard-error")?));
            }
            "--out-objects" => arguments.out_objects = Some(PathBuf::from(value("--out-objects")?)),
            "--out-outputs" => arguments.out_outputs = Some(PathBuf::from(value("--out-outputs")?)),
            "--" => {
                arguments.rustc_flags = words.by_ref().collect();
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    arguments.programs = programs.ok_or("--programs FILE is required")?;
    arguments.source = source.ok_or("--source DIR is required")?;
    arguments.root = root.ok_or("--root PATH is required")?;
    Ok(arguments)
}

/// The crate's diagnostics as one list, as native rustc would have printed them (`summary.rs`). A crate
/// that could not be packed never reaches link, so at most one of the two later lists has items.
fn crate_diagnostics(report: &Report) -> Vec<String> {
    let after_analyse = if report.pack_diagnostics.is_empty() {
        &report.link_diagnostics
    } else {
        &report.pack_diagnostics
    };
    summary::crate_diagnostics(&report.analyse_diagnostics, after_analyse)
}

/// The members of the `ar` archive a `NAME=FILE` argument names, stored as objects, under the name.
fn named_archive(store: &Store, flag: &str, entry: &str) -> Result<(String, Vec<Ref<Object>>), String> {
    let (name, file) = entry
        .split_once('=')
        .filter(|(name, file)| !name.is_empty() && !file.is_empty())
        .ok_or_else(|| format!("{flag} takes NAME=FILE, not `{entry}`"))?;
    let bytes = fs::read(file).map_err(|error| format!("cannot read {file}: {error}"))?;
    let members = wasm_rustc_store::put_archive(store, &bytes).map_err(|error| format!("{file}: {error}"))?;
    Ok((name.to_string(), members.into_iter().map(|(_, object)| object).collect()))
}

/// The native objects the command line gives the build (`natives.rs`): the libraries a crate may name,
/// and what every link of the target takes, start objects before archives.
fn native_libraries(store: &Store, arguments: &Arguments) -> Result<Available, String> {
    let mut available = Available::default();
    for entry in &arguments.native_libraries {
        let (name, objects) = named_archive(store, "--native-library", entry)?;
        available.add(name, objects);
    }
    for file in &arguments.start_objects {
        let bytes = fs::read(file).map_err(|error| format!("cannot read {file}: {error}"))?;
        let object = store.put_kind(&Object(bytes)).map_err(|error| error.to_string())?;
        let name = Path::new(file)
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("--start-object {file}: the path has no file name"))?;
        available.add_for_every_link(name.to_string(), vec![object], true);
    }
    for entry in &arguments.archives {
        let (name, objects) = named_archive(store, "--archive", entry)?;
        available.add_for_every_link(name, objects, false);
    }
    Ok(available)
}

/// `--fresh` when `WASM_RUSTC_FRESH` is set and not empty, else remembered runs: a whole tree is timed unmemoized
/// although a script of another team writes some of its `wasm-rustc-pipe` command lines.
fn default_mode() -> Mode {
    // The tool's own environment, never a program's.
    let fresh = env::var_os("WASM_RUSTC_FRESH").is_some_and(|value| !value.is_empty());
    if fresh {
        Mode::Fresh
    } else {
        Mode::Remembered
    }
}

fn print_report(report: &Report) {
    for run in &report.runs {
        println!(
            "ran program={} how={} input={} result={} wall_millis={} memory_bytes={}",
            run.role.word(),
            run.how.word(),
            run.input,
            run.result,
            run.wall_millis,
            run.memory_bytes
        );
    }
    println!("emit-elapsed millis={}", report.emit_elapsed_millis);
    let ran = report.runs.iter().filter(|run| run.how != How::Memoized).count();
    let counts = format!(
        "runs={} ran={ran} memoized={} analyse-diagnostics={} link-diagnostics={}",
        report.runs.len(),
        report.runs.len() - ran,
        report.analyse_diagnostics.len(),
        report.link_diagnostics.len()
    );
    match &report.finished {
        Finished::Linked { module } => println!("linked module={} {counts}", module.digest()),
        Finished::AnalyseFailed => println!("analyse-failed {counts}"),
        Finished::Stopped => println!("stopped {counts}"),
        Finished::PackFailed => println!("pack-failed summary=composed {counts}"),
        Finished::Analysed { units } => println!("analysed units={units} {counts}"),
        Finished::Packed { library_set, objects } => {
            println!("packed library-set={} objects={objects} {counts}", library_set.digest());
        }
        Finished::PackedMetadata { library_set } => {
            println!("packed library-set={} objects=0 code=metadata {counts}", library_set.digest());
        }
        Finished::Emitted { objects } => println!("emitted objects={} {counts}", objects.len()),
        Finished::EmitRefused { refusals } => {
            for refusal in refusals {
                let symbol = refusal.symbol.map_or_else(|| "whole-unit".to_string(), |index| index.to_string());
                println!("refused unit={} symbol={symbol} message={}", refusal.unit, refusal.message);
            }
            println!("emit-refused refusals={} {counts}", refusals.len());
        }
        Finished::LinkFailed => println!("link-failed summary=composed {counts}"),
    }
}

fn write_lines(path: &PathBuf, lines: &[String]) -> Result<(), String> {
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    fs::write(path, text).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn write_outputs(arguments: &Arguments, store: &Store, report: &Report) -> Result<(), String> {
    if let Some(path) = &arguments.out_diagnostics {
        write_lines(path, &crate_diagnostics(report))?;
    }
    if let Some(path) = &arguments.out_link_diagnostics {
        write_lines(path, &report.link_diagnostics)?;
    }
    let printed = [
        (&arguments.out_standard_output, &report.standard_output),
        (&arguments.out_standard_error, &report.standard_error),
    ];
    for (path, bytes) in printed {
        if let Some(path) = path {
            fs::write(path, bytes).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        }
    }
    if let Some(directory) = &arguments.out_objects {
        write_objects(store, directory, &report.finished)?;
    }
    if let Some(directory) = &arguments.out_outputs {
        write_output_files(store, directory, report)?;
    }
    if let Some(path) = &arguments.out_module {
        let _ = fs::remove_file(path);
        if let Finished::Linked { module } = &report.finished {
            let module = store.get_kind(*module).map_err(|error| error.to_string())?;
            fs::write(path, module.0).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

/// `--out-objects DIR`: the directory emptied, then each emitted unit's object as `<unit name>.o` and the
/// list of those names, in unit order, as `units`.
fn write_objects(store: &Store, directory: &PathBuf, finished: &Finished) -> Result<(), String> {
    let cannot = |error: io::Error| format!("cannot write {}: {error}", directory.display());
    let _ = fs::remove_dir_all(directory);
    fs::create_dir_all(directory).map_err(cannot)?;
    let Finished::Emitted { objects } = finished else {
        return Ok(());
    };

    let mut names = String::new();
    for emitted in objects {
        let unit = store.get_kind(emitted.unit).map_err(|error| error.to_string())?;
        let plain_name = !unit.name.is_empty() && !unit.name.contains(['/', '\\']) && unit.name != "..";
        if !plain_name {
            return Err(format!("a unit's name cannot be a file name: {:?}", unit.name));
        }
        let file = format!("{}.o", unit.name);
        let object = store.get_kind(emitted.object).map_err(|error| error.to_string())?;
        fs::write(directory.join(&file), object.0).map_err(cannot)?;
        names.push_str(&file);
        names.push('\n');
    }
    fs::write(directory.join("units"), names).map_err(cannot)
}

/// `--out-outputs DIR`: the directory emptied, then each output file at its name below it. The kind already
/// refuses a name with an empty, `.` or `..` part; it is checked again here because it becomes a host path.
fn write_output_files(store: &Store, directory: &PathBuf, report: &Report) -> Result<(), String> {
    let cannot = |error: io::Error| format!("cannot write below {}: {error}", directory.display());
    let _ = fs::remove_dir_all(directory);
    fs::create_dir_all(directory).map_err(cannot)?;
    for output in &report.outputs {
        let plain_parts =
            output.name.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && !part.contains('\\'));
        if !plain_parts {
            return Err(format!("an output file's name cannot be a path below the directory: {:?}", output.name));
        }
        let path = directory.join(&output.name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(cannot)?;
        }
        let bytes = store.get_kind(output.bytes).map_err(|error| error.to_string())?;
        fs::write(&path, bytes.0).map_err(cannot)?;
    }
    Ok(())
}

/// The libraries with each `--proc-macro NAME=METADATA,PROGRAM` added as a proc macro library: the crate
/// `NAME`, its metadata from the file `METADATA` (what analyse wrote for the macro crate), and its macro
/// program, the `Module` artifact of digest `PROGRAM`, which must already be in the store. It is marked as a
/// direct dependency only by `--extern`, as any library is; a library crate packed after it keeps it in its set.
fn with_proc_macros(store: &Store, libraries: Ref<LibrarySet>, words: &[String]) -> Result<Ref<LibrarySet>, String> {
    if words.is_empty() {
        return Ok(libraries);
    }
    let mut set = store.get_kind(libraries).map_err(|error| error.to_string())?;
    for word in words {
        let malformed = || format!("--proc-macro takes NAME=METADATA,PROGRAM, not `{word}`");
        let (crate_name, rest) = word.split_once('=').ok_or_else(malformed)?;
        let (metadata_file, program_hex) = rest.rsplit_once(',').ok_or_else(malformed)?;
        let program_digest = Digest::from_hex(program_hex).ok_or_else(malformed)?;
        let program: Ref<Module> = Ref::new(program_digest);
        store.get_kind(program).map_err(|error| {
            format!("--proc-macro {crate_name}: the program {program_hex} is not a module in the store: {error}")
        })?;
        let bytes = fs::read(metadata_file)
            .map_err(|error| format!("--proc-macro {crate_name}: cannot read {metadata_file}: {error}"))?;
        let metadata = store.put_kind(&CrateMetadata(bytes)).map_err(|error| error.to_string())?;
        set.libraries.push(Library {
            crate_name: crate_name.to_string(),
            extern_name: None,
            metadata,
            code: LibraryCode::ProcMacro { program },
            source: None,
        });
    }
    set.libraries.sort_by_key(|library| (library.crate_name.clone().into_bytes(), library.metadata.digest()));
    store.put_kind(&set).map_err(|error| error.to_string())
}

/// The libraries with each named crate marked as a direct dependency (`Library.extern_name`).
fn with_direct_dependencies(
    store: &Store,
    libraries: Ref<LibrarySet>,
    externs: &[String],
) -> Result<Ref<LibrarySet>, String> {
    if externs.is_empty() {
        return Ok(libraries);
    }
    let mut set = store.get_kind(libraries).map_err(|error| error.to_string())?;
    mark_direct_dependencies(&mut set, externs)?;
    store.put_kind(&set).map_err(|error| error.to_string())
}

/// Each `--extern` word marks one library: `EXTERN=CRATE` the library whose crate name is `CRATE`, under
/// the name `EXTERN` as written (modifiers such as `priv:` and paths with `::` included, as native rustc's
/// `--extern EXTERN=<file>` has it), and `NAME` alone is `NAME=NAME`. `CRATE@DIGEST` (eight hexadecimal
/// digits or more) takes, among the libraries of that crate name, the one whose metadata's digest begins with
/// `DIGEST`: the file native rustc is given when the libraries hold two crates of one name, such as the
/// standard library's own `memchr` beside the registry's. A crate name that no library, or more than one,
/// carries is refused, because native rustc would be given one file; so is one library given under two names.
fn mark_direct_dependencies(set: &mut LibrarySet, externs: &[String]) -> Result<(), String> {
    for word in externs {
        let (extern_name, named_crate) = word
            .split_once('=')
            .unwrap_or_else(|| (word.split_once('@').map_or(word.as_str(), |(name, _)| name), word.as_str()));
        let (crate_name, metadata_prefix) = named_crate.split_once('@').unwrap_or((named_crate, ""));
        let prefix_is_hex = metadata_prefix.bytes().all(|byte| byte.is_ascii_hexdigit());
        let prefix_is_named = named_crate.contains('@');
        if prefix_is_named && (metadata_prefix.len() < 8 || !prefix_is_hex) {
            return Err(format!(
                "--extern {word}: after `@` comes the start of a metadata digest, eight hexadecimal digits or more"
            ));
        }
        let mut named = set.libraries.iter_mut().filter(|library| {
            let digest = library.metadata.digest().to_string();
            library.crate_name == crate_name && digest.starts_with(metadata_prefix)
        });
        let library = match (named.next(), named.next()) {
            (Some(library), None) => library,
            (None, _) => {
                return Err(format!("--extern {word}: no library of the crate name `{crate_name}` in the libraries"));
            }
            (Some(_), Some(_)) => {
                return Err(format!("--extern {word}: more than one library of the crate name `{crate_name}`"));
            }
        };
        if let Some(earlier) = &library.extern_name {
            return Err(format!("--extern {word}: the crate `{crate_name}` is already given as `{earlier}`"));
        }
        library.extern_name = Some(extern_name.to_string());
    }
    Ok(())
}

fn compile(arguments: &Arguments) -> Result<Result<(), PipeError>, String> {
    let store = arguments.store.as_ref().map_or_else(Store::from_environment, Store::at);
    let programs_text = fs::read_to_string(&arguments.programs)
        .map_err(|error| format!("cannot read {}: {error}", arguments.programs.display()))?;
    let programs = Programs::parse(&programs_text, arguments.scratch.as_deref())
        .map_err(|error| format!("{}: {error}", arguments.programs.display()))?;

    let mut options = request::options_from_flags(&arguments.rustc_flags, arguments.unstable_features)?;
    options.environment = request::environment_from(&arguments.environment)?;
    let source = wasm_rustc_store::put_source_tree(&store, &arguments.source).map_err(|error| error.to_string())?;
    let named_libraries = match &arguments.libraries {
        Some(hex) => Some(Digest::from_hex(hex).ok_or("--libraries is not a digest of 64 hex digits")?),
        None => programs.libraries,
    };
    let given: Ref<LibrarySet> = match named_libraries {
        Some(digest) => Ref::new(digest),
        None => store.put_kind(&LibrarySet::default()).map_err(|error| error.to_string())?,
    };
    let libraries = with_proc_macros(&store, given, &arguments.proc_macros)?;
    let ends = if arguments.analyse_alone {
        Ends::Analysis
    } else {
        let packing = Packing { libraries, crate_name: options.crate_name.clone() };
        Ends::AsRustc { packing, emit: options.emit.clone() }
    };
    let libraries = with_direct_dependencies(&store, libraries, &arguments.externs)?;
    let options = store.put_kind(&options).map_err(|error| error.to_string())?;
    let input = AnalyseInput { source, root: arguments.root.clone(), options, libraries };
    let digest = store.put_kind(&input).map_err(|error| error.to_string())?.digest();
    println!(
        "input kind={} source={} options={} libraries={} digest={digest}",
        AnalyseInput::NAME,
        source.digest(),
        options.digest(),
        libraries.digest()
    );

    let natives = native_libraries(&store, arguments)?;
    let report = match Reactor::new(&store, programs, arguments.mode, input, ends, natives).drive() {
        Ok(report) => report,
        Err(error) => return Ok(Err(error)),
    };
    print_report(&report);
    write_outputs(arguments, &store, &report)?;
    Ok(Ok(()))
}

/// `wasm-rustc-pipe libraries <digest> [--store DIR]`.
fn describe_libraries(words: &[String]) -> Result<(), String> {
    let (digest, store) = match words {
        [digest] => (digest, Store::from_environment()),
        [digest, flag, root] if flag == "--store" => (digest, Store::at(root)),
        _ => return Err("usage: wasm-rustc-pipe libraries <digest> [--store DIR]".to_string()),
    };
    let digest = Digest::from_hex(digest).ok_or("the libraries are named by a digest of 64 hex digits")?;
    let set: LibrarySet = store.get_kind(Ref::new(digest)).map_err(|error| error.to_string())?;
    let with_source = set.libraries.iter().filter(|library| library.source.is_some()).count();
    println!("libraries digest={digest} count={} with-source={with_source}", set.libraries.len());
    Ok(())
}

fn main() -> ExitCode {
    let words: Vec<String> = env::args().skip(1).collect();
    if words.first().is_some_and(|command| command == "graph") {
        let outcome = graph::GraphArguments::parse(&words[1..], default_mode())
            .and_then(|arguments| graph::run_graph(&arguments));
        return match outcome {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("wasm-rustc-pipe: {error}");
                ExitCode::from(2)
            }
        };
    }
    if words.first().is_some_and(|command| command == "libraries") {
        return match describe_libraries(&words[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("wasm-rustc-pipe: {error}");
                ExitCode::from(2)
            }
        };
    }
    let outcome = parse_arguments().and_then(|arguments| compile(&arguments));
    match outcome {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(PipeError::Fault { role, input, reason, detail, memory_bytes })) => {
            let memory = memory_bytes.map_or_else(|| "unknown".to_string(), |bytes| bytes.to_string());
            println!("FAULT program={} reason={reason} input={input} memory_bytes={memory}", role.word());
            eprintln!("wasm-rustc-pipe: {detail}");
            ExitCode::from(3)
        }
        Ok(Err(PipeError::Native { input, detail })) => {
            println!("FAULT program=analyse reason=NativeCommand input={input}");
            eprintln!("wasm-rustc-pipe: {detail}");
            ExitCode::from(3)
        }
        Ok(Err(PipeError::Store(detail))) => {
            println!("FAULT program=pipeline reason=Store");
            eprintln!("wasm-rustc-pipe: {detail}");
            ExitCode::from(3)
        }
        Ok(Err(PipeError::Abandoned)) => {
            println!("FAULT program=pipeline reason=Abandoned");
            eprintln!("wasm-rustc-pipe: a crate compiled alone waited for another");
            ExitCode::from(3)
        }
        Err(error) => {
            eprintln!("wasm-rustc-pipe: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(crate_name: &str) -> Library {
        library_of(crate_name, '0')
    }

    /// A library whose metadata digest is the one hexadecimal digit repeated.
    fn library_of(crate_name: &str, digit: char) -> Library {
        Library {
            crate_name: crate_name.to_string(),
            extern_name: None,
            metadata: Ref::new(Digest::from_hex(&digit.to_string().repeat(64)).expect("64 hex digits")),
            code: LibraryCode::Objects { objects: Vec::new() },
            source: None,
        }
    }

    fn marked(externs: &[&str]) -> Result<Vec<Option<String>>, String> {
        let mut set =
            LibrarySet { libraries: vec![library("parametrized_trait"), library("shared"), library("plain")] };
        let words: Vec<String> = externs.iter().map(ToString::to_string).collect();
        mark_direct_dependencies(&mut set, &words)?;
        Ok(set.libraries.into_iter().map(|library| library.extern_name).collect())
    }

    /// Catches a renamed or modified `--extern` (rustc's tests' `aux-crate: foreign=...`, `priv:shared=...`)
    /// being looked up by the whole word, or its name losing the modifier; and a library marked twice.
    #[test]
    fn an_extern_may_rename_its_crate() {
        let names = marked(&["foreign=parametrized_trait", "priv:shared=shared", "plain"]).expect("three crates");
        assert_eq!(names, [Some("foreign".to_string()), Some("priv:shared".to_string()), Some("plain".to_string())]);
        assert!(marked(&["a=plain", "b=plain"]).is_err());
        assert!(marked(&["foreign"]).is_err());
    }

    /// Catches a crate name that two libraries carry (the standard library's own `memchr` beside a registry
    /// `memchr`) being refused when the digest names one, being taken without it, or the digest's text ending up
    /// in the extern name.
    #[test]
    fn a_digest_picks_one_of_two_crates_of_one_name() {
        let marked_in_two = |externs: &[&str]| -> Result<Vec<Option<String>>, String> {
            let mut set = LibrarySet { libraries: vec![library_of("memchr", 'a'), library_of("memchr", 'b')] };
            let words: Vec<String> = externs.iter().map(ToString::to_string).collect();
            mark_direct_dependencies(&mut set, &words)?;
            Ok(set.libraries.into_iter().map(|library| library.extern_name).collect())
        };
        assert!(marked_in_two(&["memchr"]).is_err());
        assert!(marked_in_two(&["memchr@bbbb"]).is_err());
        let named = marked_in_two(&["memchr@bbbbbbbb"]).expect("one memchr named");
        assert_eq!(named, [None, Some("memchr".to_string())]);
        let renamed = marked_in_two(&["fast=memchr@aaaaaaaa"]).expect("renamed");
        assert_eq!(renamed, [Some("fast".to_string()), None]);
    }
}
