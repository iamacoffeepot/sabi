//! Makes `LibrarySet` artifacts in the store, from libraries native rustc built or from crates
//! that went through the pipeline's own programs, and tries a link against one:
//!
//! ```text
//! sabi-sysroot <directory> [--source <source directory> <virtual prefix>]
//! sabi-sysroot from-run --run <analyse run directory> --crate-name <name> [--extern-name <text>]
//!                         --emit-program <digest> --runner <sabi-run> --report <directory>
//! sabi-sysroot join [--extern <text>=<crate name>]... <library set digest>...
//! sabi-sysroot through-module --run <analyse run directory> --program <digest> --runner <sabi-run>
//! sabi-sysroot signatures --report <file> <crate name>=<analyse run directory>...
//! sabi-sysroot link --run <analyse run directory> --libraries <library set digest>
//!                     --emit-program <digest> --link-program <digest> --runner <sabi-run> --report <directory>
//!                     [--output component|command] [--start-objects <file>,...] [--archives <name>=<file>,...]
//! ```
//!
//! The first form packs every `.rlib` in a directory. With `--source`, every library of the set
//! refers to one `SourceTree` holding the files under the source directory, keyed by
//! `<virtual prefix>/<path>`; the prefix is the path the libraries' metadata records for that
//! directory, without the leading `/` (`rustc/<commit>/library`).
//!
//! `from-run` takes a crate the analyse program compiled, runs every unit through the emit
//! program, writes what each came to into the report directory, and packs the crate's metadata
//! with the objects that did emit as a set of one library, whose `source` is the tree the run
//! compiled, copied into the store with its files. `join` makes one set of several; with
//! `--extern`, the libraries named get that text as their `extern_name` (as after rustc's
//! `--extern`, modifiers included) and every other library gets none, which is how a crate sees
//! the crates it names and the ones it only reaches through them. `through-module` runs the
//! analyse program as a module on the input packed in a run directory and stages the result
//! there as the native tools do. `signatures` reads every unit of the crates named and writes
//! each function name that two units give different WASM signatures, and beside it
//! (`<file>.text-only`) each whose Cranelift text alone differs (`src/signatures.rs`).
//! `link` does the same emit for a program crate and gives its objects, with a library set, to
//! the link program.
//!
//! The store is the one `sabi-store` finds: `SABI_STORE`. Standard output is one
//! line, status first, then `key=value` pairs.

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "CLI binary prints to stdout/stderr")]

mod archive;
mod module;
mod pack;
mod pipeline;
mod runner;
mod signatures;

use pipeline::{Analysed, Tally, Unit};
use runner::Runner;
use sabi_contracts::{
    Digest, Kind, Library, LibraryCode, LibrarySet, LinkInput, LinkLibraries, LinkOutcome, LinkOutput, LinkResult,
    NativeLibrary, Object, Ref,
};
use sabi_store::Store;
use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage:
  sabi-sysroot <directory of .rlib files> [--source <source directory> <virtual prefix>]
  sabi-sysroot from-run --run <dir> --crate-name <name> [--extern-name <text>] --emit-program <digest> --runner <sabi-run> --report <dir>
  sabi-sysroot join [--extern <text>=<crate name>]... <library set digest>...
  sabi-sysroot through-module --run <dir> --program <digest> --runner <sabi-run>
  sabi-sysroot signatures --report <file> <crate name>=<dir>...
  sabi-sysroot link --run <dir> --libraries <digest> --emit-program <digest> --link-program <digest> --runner <sabi-run> --report <dir>
                      [--output component|command] [--start-objects <file>,...] [--archives <name>=<file>,...]";

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let store = Store::from_environment();
    let outcome = match arguments[..] {
        ["from-run", ref flags @ ..] => Flags::parse(flags).and_then(|flags| from_run(&store, &flags)),
        ["join", ref words @ ..] if !words.is_empty() => join(&store, words),
        ["through-module", ref flags @ ..] => Flags::parse(flags).and_then(|flags| through_module(&store, &flags)),
        ["signatures", "--report", report, ref runs @ ..] if !runs.is_empty() => signatures(Path::new(report), runs),
        ["link", ref flags @ ..] => Flags::parse(flags).and_then(|flags| link(&store, &flags)),
        [directory] => pack_directory(&store, Path::new(directory), None),
        [directory, "--source", source, prefix] => {
            pack_directory(&store, Path::new(directory), Some((Path::new(source), prefix)))
        }
        _ => Err(USAGE.to_owned()),
    };

    match outcome {
        Ok(line) => {
            let _ = writeln!(io::stdout(), "{line}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            let _ = writeln!(io::stderr(), "sabi-sysroot: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The `--name value` pairs after a command word.
struct Flags<'a>(BTreeMap<&'a str, &'a str>);

impl<'a> Flags<'a> {
    fn parse(words: &[&'a str]) -> Result<Self, String> {
        let mut flags = BTreeMap::new();
        for pair in words.chunks(2) {
            let (Some(name), [_, value]) = (pair[0].strip_prefix("--"), pair) else {
                return Err(USAGE.to_owned());
            };
            flags.insert(name, *value);
        }
        Ok(Self(flags))
    }

    fn optional(&self, name: &str) -> Option<&'a str> {
        self.0.get(name).copied()
    }

    fn required(&self, name: &str) -> Result<&'a str, String> {
        self.optional(name).ok_or_else(|| format!("--{name} is required\n{USAGE}"))
    }

    fn digest(&self, name: &str) -> Result<Digest, String> {
        let text = self.required(name)?;
        Digest::from_hex(text).ok_or_else(|| format!("--{name} {text}: not a digest"))
    }
}

#[allow(clippy::needless_pass_by_value)]
fn store_error(error: sabi_store::StoreError) -> String {
    format!("the store: {error}")
}

fn pack_directory(store: &Store, directory: &Path, source: Option<(&Path, &str)>) -> Result<String, String> {
    let source = match source {
        Some((source_directory, prefix)) => Some(pack::source_tree(store, source_directory, prefix)?),
        None => None,
    };

    let libraries = rlibs_in(directory)?
        .iter()
        .map(|rlib| pack::library(store, rlib, source))
        .collect::<Result<Vec<Library>, String>>()?;
    if libraries.is_empty() {
        return Err(format!("{}: no .rlib files", directory.display()));
    }

    let object_count: usize = libraries.iter().map(object_count).sum();
    let library_count = libraries.len();
    let set = store.put_kind(&pack::library_set(libraries)).map_err(store_error)?;
    let source_files = match source {
        Some(tree) => store.get_kind(tree).map_err(store_error)?.files.len(),
        None => 0,
    };
    Ok(format!(
        "packed library_set={} libraries={library_count} objects={object_count} source_files={source_files}",
        set.digest()
    ))
}

fn rlibs_in(directory: &Path) -> Result<Vec<PathBuf>, String> {
    let located = |error: io::Error| format!("{}: {error}", directory.display());
    let mut rlibs = Vec::new();
    for entry in fs::read_dir(directory).map_err(located)? {
        let path = entry.map_err(located)?.path();
        if path.extension().is_some_and(|extension| extension == "rlib") {
            rlibs.push(path);
        }
    }
    Ok(rlibs)
}

fn object_count(library: &Library) -> usize {
    match &library.code {
        LibraryCode::Objects { objects } => objects.len(),
        LibraryCode::ProcMacro { .. } | LibraryCode::Metadata {} => 0,
    }
}

/// Every unit of an analysed crate through the emit program, with the report written.
fn emit_all(store: &Store, flags: &Flags<'_>) -> Result<(Analysed, Tally), String> {
    let runner = Runner { store, binary: Path::new(flags.required("runner")?) };
    let emit_program = flags.digest("emit-program")?;
    let analysed = pipeline::analysed(Path::new(flags.required("run")?))?;

    let units = analysed
        .units
        .iter()
        .map(|unit| pipeline::emit(&runner, emit_program, unit))
        .collect::<Result<Vec<Unit>, String>>()?;
    let tally = pipeline::tally(&units, Path::new(flags.required("report")?))?;
    Ok((analysed, tally))
}

fn counts(tally: &Tally) -> String {
    format!(
        "units={} functions={} data={} objects={} refused_units={} faulted_units={} refusals={}",
        tally.units,
        tally.functions,
        tally.data,
        tally.objects.len(),
        tally.refused_units,
        tally.faulted_units,
        tally.refusals
    )
}

fn from_run(store: &Store, flags: &Flags<'_>) -> Result<String, String> {
    let crate_name = flags.required("crate-name")?;
    let (analysed, tally) = emit_all(store, flags)?;
    let (source, source_files) = module::carried_source(Path::new(flags.required("run")?), store)?;

    // The library is packed whatever emitted: its metadata is what a crate that depends on it is
    // compiled against, and the counts beside the digest say how much of its code is there.
    let library = Library {
        crate_name: crate_name.to_owned(),
        extern_name: flags.optional("extern-name").map(str::to_owned),
        metadata: store.put_kind(&analysed.metadata).map_err(store_error)?,
        code: LibraryCode::Objects { objects: tally.objects.clone() },
        source: Some(source),
    };
    let set = store.put_kind(&pack::library_set(vec![library])).map_err(store_error)?;
    Ok(format!(
        "emitted crate={crate_name} {} source_files={source_files} library_set={}",
        counts(&tally),
        set.digest()
    ))
}

/// The words of `join`: `--extern <text>=<crate name>` pairs, then set digests.
fn join(store: &Store, words: &[&str]) -> Result<String, String> {
    let mut externs = BTreeMap::new();
    let mut libraries = Vec::new();
    let mut rest = words.iter();
    while let Some(word) = rest.next() {
        if *word == "--extern" {
            let pair = rest.next().ok_or_else(|| USAGE.to_owned())?;
            let (text, crate_name) =
                pair.rsplit_once('=').ok_or_else(|| format!("--extern {pair}: not <text>=<crate name>"))?;
            if externs.insert(crate_name, text).is_some() {
                return Err(format!("--extern names the crate {crate_name} twice"));
            }
            continue;
        }

        let digest = Digest::from_hex(word).ok_or_else(|| format!("{word}: not a digest"))?;
        let set: LibrarySet = store.get_kind(Ref::new(digest)).map_err(store_error)?;
        libraries.extend(set.libraries);
    }

    let named = name_externs(&mut libraries, &externs)?;
    let library_count = libraries.len();
    let object_count: usize = libraries.iter().map(object_count).sum();
    let set = store.put_kind(&pack::library_set(libraries)).map_err(store_error)?;
    Ok(format!("joined library_set={} libraries={library_count} objects={object_count} externs={named}", set.digest()))
}

/// Gives each library the `--extern` text that names its crate, and none to the others. With no
/// `--extern` at all the libraries keep what they came with.
fn name_externs(libraries: &mut [Library], externs: &BTreeMap<&str, &str>) -> Result<usize, String> {
    if externs.is_empty() {
        return Ok(0);
    }

    let mut named = 0;
    for library in libraries.iter_mut() {
        library.extern_name = externs.get(library.crate_name.as_str()).map(|text| (*text).to_owned());
        named += usize::from(library.extern_name.is_some());
    }
    for crate_name in externs.keys() {
        let matches = libraries.iter().filter(|library| library.crate_name == *crate_name).count();
        if matches != 1 {
            return Err(format!("--extern names the crate {crate_name}, which {matches} libraries of the sets are"));
        }
    }
    Ok(named)
}

fn through_module(store: &Store, flags: &Flags<'_>) -> Result<String, String> {
    let runner = Runner { store, binary: Path::new(flags.required("runner")?) };
    let run = Path::new(flags.required("run")?);
    match module::through(run, &runner, flags.digest("program")?)? {
        Ok((result, staged)) => Ok(format!("ran result={result} staged={staged}")),
        Err(fault) => {
            let file = run.join("module-fault");
            pipeline::write(&file, &fault)?;
            Ok(format!("module-fault detail={}", file.display()))
        }
    }
}

fn signatures(report: &Path, runs: &[&str]) -> Result<String, String> {
    let mut seen = signatures::Signatures::default();
    let mut units = 0;
    for pair in runs {
        let (crate_name, run) =
            pair.split_once('=').ok_or_else(|| format!("{pair}: not <crate name>=<run directory>"))?;
        for framed in pipeline::analysed(Path::new(run))?.units {
            let unit: sabi_contracts::UnitIr =
                sabi_contracts::unframe(&framed).map_err(|error| format!("a unit of {crate_name}: {error}"))?;
            seen.take(crate_name, &unit);
            units += 1;
        }
    }

    let (conflicts, conflict_rows) = seen.conflicts();
    let (text_only, text_rows) = seen.text_only();
    pipeline::write(&report.to_path_buf(), &conflict_rows)?;
    pipeline::write(&report.with_extension("text-only"), &text_rows)?;
    Ok(format!(
        "signatures crates={} units={units} shared_functions={} conflicts={conflicts} text_only={text_only} detail={}",
        runs.len(),
        seen.names(),
        report.display()
    ))
}

fn link(store: &Store, flags: &Flags<'_>) -> Result<String, String> {
    let report = Path::new(flags.required("report")?);
    let libraries = flags.digest("libraries")?;
    let link_program = flags.digest("link-program")?;
    let (analysed, tally) = emit_all(store, flags)?;
    if tally.objects.len() != tally.units {
        return Ok(format!("link-skipped why=program-did-not-emit {}", counts(&tally)));
    }

    // A link reads only each library's name and objects, so its input cites that much of the set and no more.
    let library_set: LibrarySet = store.get_kind(Ref::new(libraries)).map_err(store_error)?;
    // The libraries rustc links the crate with, in its order (contracts revision 4). An empty list is the producer
    // not stating one, and `LinkLibraries::of` then gives every library of the set in the set's order; the line says
    // which, because with two libraries that define one symbol (the two panic runtimes) only a stated list is right.
    let crate_list = if analysed.linked_libraries.is_empty() {
        "unstated"
    } else {
        "stated"
    };
    let link_libraries = LinkLibraries::of(&library_set, &analysed.linked_libraries)
        .map_err(|index| format!("analyse links library {index}, which the library set does not hold"))?;
    let linked_count = link_libraries.libraries.len();
    let libraries = store.put_kind(&link_libraries).map_err(store_error)?;

    let output = match flags.optional("output") {
        None | Some("component") => LinkOutput::Component,
        Some("command") => LinkOutput::Command,
        Some(other) => return Err(format!("--output is component or command, not `{other}`")),
    };
    let symbols = analysed.symbols.iter().map(|object| store.put_kind(object).map_err(store_error));
    let mut objects = symbols.collect::<Result<Vec<_>, _>>()?;
    objects.extend(tally.objects);
    let input = LinkInput {
        output,
        objects,
        libraries,
        directives: analysed.link,
        options: store.put_kind(&analysed.options).map_err(store_error)?,
        native: native_libraries(store, flags.optional("start-objects"), flags.optional("archives"))?,
        named_native: Vec::new(),
        missing_native: Vec::new(),
    };
    let input = store.put_kind(&input).map_err(store_error)?;

    let runner = Runner { store, binary: Path::new(flags.required("runner")?) };
    let result = match runner.run(link_program, input.digest(), LinkResult::NAME)? {
        Ok(result) => result,
        Err(fault) => {
            pipeline::write(&report.join("link-fault"), &fault)?;
            return Ok(format!("link-fault input={} detail={}", input.digest(), report.join("link-fault").display()));
        }
    };

    let result: LinkResult = store.get_kind(Ref::new(result)).map_err(store_error)?;
    let diagnostics = store.get_kind(result.diagnostics).map_err(store_error)?.items;
    let diagnostics_file = report.join("link-diagnostics.json");
    let diagnostic_lines = diagnostics.len();
    let mut diag_text = String::new();
    for item in &diagnostics {
        let _ = writeln!(diag_text, "{item}");
    }
    pipeline::write(&diagnostics_file, &diag_text)?;

    match result.outcome {
        LinkOutcome::Failed {} => Ok(format!(
            "link-failed input={} diagnostics={diagnostic_lines} crate_list={crate_list} link_libraries={linked_count} detail={}",
            input.digest(),
            diagnostics_file.display()
        )),
        LinkOutcome::Linked { module } => {
            let bytes = store.get_kind(module).map_err(store_error)?.0;
            let file = report.join("module.wasm");
            fs::write(&file, &bytes).map_err(|error| format!("{}: {error}", file.display()))?;
            Ok(format!(
                "linked module={} bytes={} diagnostics={diagnostic_lines} crate_list={crate_list} link_libraries={linked_count} path={}",
                module.digest(),
                bytes.len(),
                file.display()
            ))
        }
    }
}

/// Objects that are not a Rust crate, in link order: each start object linked whole, then each archive
/// (`<name>=<file>`, the name as rustc's `-l` gives it) as its members, taken as needed. A target's C library and
/// start object are such files; no program of the pipeline compiles them.
fn native_libraries(
    store: &Store,
    start_objects: Option<&str>,
    archives: Option<&str>,
) -> Result<Vec<NativeLibrary>, String> {
    let read = |file: &str| fs::read(file).map_err(|error| format!("{file}: {error}"));
    let listed = |list: Option<&str>| {
        list.unwrap_or_default().split(',').filter(|item| !item.is_empty()).map(str::to_owned).collect::<Vec<_>>()
    };
    let mut native = Vec::new();

    for file in listed(start_objects) {
        let name = Path::new(&file).file_name().and_then(|name| name.to_str()).unwrap_or_default().to_owned();
        let object = store.put_kind(&Object(read(&file)?)).map_err(store_error)?;
        native.push(NativeLibrary { name, objects: vec![object], always: true });
    }

    for item in listed(archives) {
        let (name, file) = item.split_once('=').ok_or_else(|| format!("an archive is <name>=<file>, not `{item}`"))?;
        let bytes = read(file)?;
        let mut objects = Vec::new();
        for member in archive::members(&bytes).map_err(|error| format!("{file}: {error}"))? {
            objects.push(store.put_kind(&Object(member.bytes.to_vec())).map_err(store_error)?);
        }
        native.push(NativeLibrary { name: name.to_owned(), objects, always: false });
    }
    Ok(native)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sabi_contracts::{CrateMetadata, Digest};

    fn library(crate_name: &str, extern_name: Option<&str>) -> Library {
        Library {
            crate_name: crate_name.to_owned(),
            extern_name: extern_name.map(str::to_owned),
            metadata: Ref::<CrateMetadata>::new(Digest::of(crate_name.as_bytes())),
            code: LibraryCode::Objects { objects: Vec::new() },
            source: None,
        }
    }

    /// Catches a crate reached only through another keeping a name from an earlier join, and
    /// the text of a renamed dependency (`core=rustc_std_workspace_core`) landing on the crate
    /// called `core`: either makes rustc resolve a path to the wrong crate.
    #[test]
    fn an_extern_text_goes_to_the_crate_it_names_and_the_rest_lose_theirs() {
        let mut libraries = vec![
            library("core", Some("core")),
            library("rustc_std_workspace_core", None),
            library("alloc", Some("stale")),
        ];
        let externs = BTreeMap::from([("rustc_std_workspace_core", "priv,noprelude:core")]);

        assert_eq!(name_externs(&mut libraries, &externs), Ok(1));
        let names: Vec<Option<&str>> = libraries.iter().map(|library| library.extern_name.as_deref()).collect();
        assert_eq!(names, [None, Some("priv,noprelude:core"), None]);
    }

    /// Catches a push that compiles against a set which lacks a crate the command names: rustc
    /// would then say the crate cannot be found, far from the cause.
    #[test]
    fn an_extern_for_a_crate_no_set_holds_is_refused() {
        let mut libraries = vec![library("core", None)];
        let externs = BTreeMap::from([("alloc", "alloc")]);

        assert!(name_externs(&mut libraries, &externs).expect_err("missing extern must fail").contains("alloc"));
    }

    /// Catches a final join, which names nothing, wiping names a set came with.
    #[test]
    fn a_join_without_externs_keeps_every_name() {
        let mut libraries = vec![library("core", Some("core"))];

        assert_eq!(name_externs(&mut libraries, &BTreeMap::new()), Ok(0));
        assert_eq!(libraries[0].extern_name.as_deref(), Some("core"));
    }
}
