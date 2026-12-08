//! Parallel DAG execution for `wasm-rustc-pipe graph`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::fmt::Write as _;
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::Instant;

use wasm_rustc_contracts::{
    AnalyseInput, CrateMetadata, EnvironmentVariable, Kind, Library, LibraryCode, LibrarySet, Object, Ref,
    UnstableFeatures,
};
use wasm_rustc_digest::Digest;
use wasm_rustc_run::Mode;
use wasm_rustc_store::Store;

use crate::graph::{BuildGraph, CrateSpec};
use crate::natives::Available;
use crate::reactor::{Ends, Finished, How, Packing, Permits, PipeError, Reactor, Report};
use crate::request;
use crate::rules::Programs;
use crate::summary;

/// Command-line arguments for `wasm-rustc-pipe graph`.
pub struct GraphArguments {
    pub graph: PathBuf,
    pub programs: PathBuf,
    pub libraries: Option<String>,
    pub store: Option<PathBuf>,
    pub mode: Mode,
    pub jobs: usize,
    pub scratch: Option<PathBuf>,
    pub log_dir: Option<PathBuf>,
    pub out_dir: Option<PathBuf>,
    pub native_libraries: Vec<String>,
    pub start_objects: Vec<String>,
    pub archives: Vec<String>,
}

impl GraphArguments {
    pub fn parse(words: &[String], default_mode: Mode) -> Result<Self, String> {
        let mut graph = None;
        let mut programs = None;
        let mut libraries = None;
        let mut store = None;
        let mut mode = default_mode;
        let mut jobs = thread::available_parallelism().map_or(1, NonZeroUsize::get);
        let mut scratch = None;
        let mut log_dir = None;
        let mut out_dir = None;
        let mut native_libraries = Vec::new();
        let mut start_objects = Vec::new();
        let mut archives = Vec::new();

        let mut iter = words.iter();
        while let Some(word) = iter.next() {
            let mut value = |flag: &str| iter.next().cloned().ok_or_else(|| format!("{flag} needs a value"));
            match word.as_str() {
                "--graph" => graph = Some(PathBuf::from(value("--graph")?)),
                "--programs" => programs = Some(PathBuf::from(value("--programs")?)),
                "--libraries" => libraries = Some(value("--libraries")?),
                "--store" => store = Some(PathBuf::from(value("--store")?)),
                "--twice" => mode = Mode::Twice,
                "--fresh" => mode = Mode::Fresh,
                "--jobs" | "-j" => {
                    let raw = value(word)?;
                    jobs = raw
                        .parse::<usize>()
                        .ok()
                        .filter(|&count| count > 0)
                        .ok_or_else(|| format!("--jobs takes a positive integer, not `{raw}`"))?;
                }
                "--scratch" => scratch = Some(PathBuf::from(value("--scratch")?)),
                "--log-dir" => log_dir = Some(PathBuf::from(value("--log-dir")?)),
                "--out-dir" => out_dir = Some(PathBuf::from(value("--out-dir")?)),
                "--native-library" => native_libraries.push(value("--native-library")?),
                "--start-object" => start_objects.push(value("--start-object")?),
                "--archive" => archives.push(value("--archive")?),
                other => return Err(format!("unknown argument `{other}`")),
            }
        }

        Ok(Self {
            graph: graph.ok_or("--graph FILE is required")?,
            programs: programs.ok_or("--programs FILE is required")?,
            libraries,
            store,
            mode,
            jobs,
            scratch,
            log_dir,
            out_dir,
            native_libraries,
            start_objects,
            archives,
        })
    }
}

fn load_archive_objects(store: &Store, path: &Path) -> Result<Vec<Ref<Object>>, String> {
    let bytes = fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let members =
        wasm_rustc_store::put_archive(store, &bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(members.into_iter().map(|(_, object)| object).collect())
}

fn named_pair<'a>(flag: &str, entry: &'a str) -> Result<(&'a str, &'a str), String> {
    entry
        .split_once('=')
        .filter(|(name, file)| !name.is_empty() && !file.is_empty())
        .ok_or_else(|| format!("{flag} takes NAME=FILE, not `{entry}`"))
}

fn build_natives(store: &Store, graph: &BuildGraph, arguments: &GraphArguments) -> Result<Available, String> {
    let mut available = Available::default();
    for (name, path) in &graph.native_libraries {
        available.add(name.clone(), load_archive_objects(store, path)?);
    }
    for entry in &arguments.native_libraries {
        let (name, file) = named_pair("--native-library", entry)?;
        available.add(name.to_string(), load_archive_objects(store, Path::new(file))?);
    }
    for path in &graph.start_objects {
        let bytes = fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let object = store.put_kind(&Object(bytes)).map_err(|error| error.to_string())?;
        let name = path
            .file_name()
            .and_then(|file| file.to_str())
            .ok_or_else(|| format!("start object {} has no file name", path.display()))?;
        available.add_for_every_link(name.to_string(), vec![object], true);
    }
    for file in &arguments.start_objects {
        let path = Path::new(file);
        let bytes = fs::read(path).map_err(|error| format!("cannot read {file}: {error}"))?;
        let object = store.put_kind(&Object(bytes)).map_err(|error| error.to_string())?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("--start-object {file}: the path has no file name"))?;
        available.add_for_every_link(name.to_string(), vec![object], true);
    }
    for (name, path) in &graph.archives {
        available.add_for_every_link(name.clone(), load_archive_objects(store, path)?, false);
    }
    for entry in &arguments.archives {
        let (name, file) = named_pair("--archive", entry)?;
        available.add_for_every_link(name.to_string(), load_archive_objects(store, Path::new(file))?, false);
    }
    Ok(available)
}

fn load_proc_macros(store: &Store, graph: &BuildGraph) -> Result<BTreeMap<String, Library>, String> {
    let mut loaded = BTreeMap::new();
    for (id, spec) in &graph.proc_macros {
        let digest = Digest::from_hex(&spec.program_digest)
            .ok_or_else(|| format!("proc_macro `{id}`: program_digest is not 64 hex digits"))?;
        let bytes = fs::read(&spec.metadata_path)
            .map_err(|error| format!("proc_macro `{id}`: cannot read {}: {error}", spec.metadata_path.display()))?;
        let metadata = store.put_kind(&CrateMetadata(bytes)).map_err(|error| error.to_string())?;
        loaded.insert(
            id.clone(),
            Library {
                crate_name: spec.crate_name.clone(),
                extern_name: None,
                metadata,
                code: LibraryCode::ProcMacro { program: Ref::new(digest) },
                source: None,
            },
        );
    }
    Ok(loaded)
}

struct SchedulerState {
    remaining_deps: Vec<usize>,
    /// `(priority, Reverse(crate_index))` so the deepest critical path runs first deterministically.
    ready: BinaryHeap<(usize, Reverse<usize>)>,
    packed: Vec<Option<Library>>,
    completed: usize,
    ok_count: usize,
    failed: Option<String>,
}

struct CrateOutcome {
    status: &'static str,
    detail: String,
    packed_library: Option<Library>,
    wall_millis: u64,
}

fn canonicalize_libraries(libraries: &mut Vec<Library>) {
    libraries.sort_by(|left, right| {
        left.crate_name.cmp(&right.crate_name).then_with(|| left.metadata.digest().cmp(&right.metadata.digest()))
    });
    libraries.dedup_by(|right, left| {
        left.crate_name == right.crate_name && left.metadata.digest() == right.metadata.digest()
    });
}

fn find_new_library(packed_set: &LibrarySet, prior: &[Library], crate_id: &str) -> Result<Library, String> {
    let prior_digests: BTreeSet<Digest> = prior.iter().map(|lib| lib.metadata.digest()).collect();
    packed_set
        .libraries
        .iter()
        .find(|lib| !prior_digests.contains(&lib.metadata.digest()))
        .cloned()
        .ok_or_else(|| format!("crate `{crate_id}`: packed LibrarySet did not add a new library"))
}

struct RunContext<'a> {
    store: &'a Store,
    programs: &'a Programs,
    mode: Mode,
    natives: &'a Available,
    permits: &'a Arc<Permits>,
    base_libraries: &'a LibrarySet,
    proc_macros: &'a BTreeMap<String, Library>,
    graph: &'a BuildGraph,
    log_dir: Option<&'a Path>,
    out_dir: Option<&'a Path>,
}

#[allow(clippy::too_many_lines, reason = "straight-line single-crate assembly and result dispatch")]
fn compile_graph_crate(
    context: &RunContext<'_>,
    crate_index: usize,
    transitive_libraries: &[Library],
    direct_meta_digests: &[(String, Digest)],
) -> Result<CrateOutcome, String> {
    let spec = &context.graph.crates[crate_index];
    let started = Instant::now();

    let unstable = if spec.allow_unstable_features {
        UnstableFeatures::Allow
    } else {
        UnstableFeatures::Stable
    };
    let mut options =
        request::options_from_flags(&spec.flags, unstable).map_err(|error| format!("crate `{}`: {error}", spec.id))?;
    options.environment =
        spec.env.iter().map(|(name, value)| EnvironmentVariable { name: name.clone(), value: value.clone() }).collect();
    if options.crate_name.is_empty() {
        options.crate_name.clone_from(&spec.crate_name);
    }

    let source = wasm_rustc_store::put_source_tree(context.store, &spec.source_dir)
        .map_err(|error| format!("crate `{}` source {}: {error}", spec.id, spec.source_dir.display()))?;

    let mut base_and_trans = context.base_libraries.libraries.clone();
    base_and_trans.extend(transitive_libraries.iter().cloned());
    canonicalize_libraries(&mut base_and_trans);
    let packing_libraries = context
        .store
        .put_kind(&LibrarySet { libraries: base_and_trans.clone() })
        .map_err(|error| format!("crate `{}`: {error}", spec.id))?;

    let mut direct_set = base_and_trans.clone();
    for (extern_name, meta_digest) in direct_meta_digests {
        let Some(entry) = direct_set
            .iter_mut()
            .find(|library| library.metadata.digest() == *meta_digest && library.extern_name.is_none())
        else {
            return Err(format!(
                "crate `{}`: direct dependency `{extern_name}` ({meta_digest}) missing from transitive libraries",
                spec.id
            ));
        };
        entry.extern_name = Some(extern_name.clone());
    }
    let direct_pm_ids: BTreeSet<&str> = spec.proc_macro_deps.iter().map(|dep| dep.proc_macro_id.as_str()).collect();
    for &anc_index in &context.graph.transitive_deps[crate_index] {
        for pm_dep in &context.graph.crates[anc_index].proc_macro_deps {
            if !direct_pm_ids.contains(pm_dep.proc_macro_id.as_str()) {
                direct_set.push(context.proc_macros[&pm_dep.proc_macro_id].clone());
            }
        }
    }
    for pm_dep in &spec.proc_macro_deps {
        let mut library = context.proc_macros[&pm_dep.proc_macro_id].clone();
        library.extern_name = Some(pm_dep.extern_name.clone());
        direct_set.push(library);
    }
    canonicalize_libraries(&mut direct_set);
    let libraries = context
        .store
        .put_kind(&LibrarySet { libraries: direct_set })
        .map_err(|error| format!("crate `{}`: {error}", spec.id))?;

    let options_ref = context.store.put_kind(&options).map_err(|error| format!("crate `{}`: {error}", spec.id))?;
    let input = AnalyseInput { source, root: spec.root.clone(), options: options_ref, libraries };
    let input_digest =
        context.store.put_kind(&input).map_err(|error| format!("crate `{}`: {error}", spec.id))?.digest();

    let packing = Packing { libraries: packing_libraries, crate_name: options.crate_name.clone() };
    let ends = Ends::AsRustc { packing, emit: options.emit };
    let report =
        Reactor::new(context.store, context.programs.clone(), context.mode, input, ends, context.natives.clone())
            .with_permits(Arc::clone(context.permits))
            .drive()
            .map_err(|error| format_pipe_error(&spec.id, error))?;

    let wall_millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if let Some(dir) = context.log_dir {
        write_crate_log(dir, spec, input_digest, &report)?;
    }

    let diagnostics = combined_diagnostics(&report);
    match &report.finished {
        Finished::Packed { library_set, objects } => {
            let packed_set = context.store.get_kind(*library_set).map_err(|error| error.to_string())?;
            let library = find_new_library(&packed_set, &base_and_trans, &spec.id)?;
            Ok(CrateOutcome {
                status: "packed",
                detail: format!("library-set={} objects={objects}", library_set.digest()),
                packed_library: Some(library),
                wall_millis,
            })
        }
        Finished::PackedMetadata { library_set } => {
            let packed_set = context.store.get_kind(*library_set).map_err(|error| error.to_string())?;
            let library = find_new_library(&packed_set, &base_and_trans, &spec.id)?;
            Ok(CrateOutcome {
                status: "packed-metadata",
                detail: format!("library-set={}", library_set.digest()),
                packed_library: Some(library),
                wall_millis,
            })
        }
        Finished::Linked { module } => {
            let module_path = spec
                .out_module
                .clone()
                .or_else(|| context.out_dir.map(|dir| dir.join(format!("{}.wasm", spec.crate_name))));
            if let Some(path) = module_path {
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)
                        .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
                }
                let bytes = context.store.get_kind(*module).map_err(|error| error.to_string())?.0;
                fs::write(&path, bytes).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
            }
            Ok(CrateOutcome {
                status: "linked",
                detail: format!("module={}", module.digest()),
                packed_library: None,
                wall_millis,
            })
        }
        Finished::Emitted { objects } => Ok(CrateOutcome {
            status: "emitted",
            detail: format!("objects={}", objects.len()),
            packed_library: None,
            wall_millis,
        }),
        Finished::Analysed { units } => {
            Ok(CrateOutcome { status: "analysed", detail: format!("units={units}"), packed_library: None, wall_millis })
        }
        Finished::Stopped => {
            Ok(CrateOutcome { status: "stopped", detail: String::new(), packed_library: None, wall_millis })
        }
        Finished::AnalyseFailed | Finished::PackFailed | Finished::LinkFailed => {
            let tail = diagnostics.into_iter().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>();
            Err(format!("crate `{}` failed:\n{}", spec.id, tail.join("\n")))
        }
        Finished::EmitRefused { refusals } => {
            let reasons: Vec<String> =
                refusals.iter().map(|item| format!("unit={} message={}", item.unit, item.message)).collect();
            Err(format!("crate `{}` emit refused ({}): {}", spec.id, refusals.len(), reasons.join("; ")))
        }
    }
}

fn combined_diagnostics(report: &Report) -> Vec<String> {
    let after_analyse = if report.pack_diagnostics.is_empty() {
        &report.link_diagnostics
    } else {
        &report.pack_diagnostics
    };
    summary::crate_diagnostics(&report.analyse_diagnostics, after_analyse)
}

fn format_pipe_error(crate_id: &str, error: PipeError) -> String {
    match error {
        PipeError::Fault { role, input, reason, detail, .. } => {
            format!("crate `{crate_id}` fault program={} reason={reason} input={input}: {detail}", role.word())
        }
        PipeError::Native { input, detail } => {
            format!("crate `{crate_id}` native fault input={input}: {detail}")
        }
        PipeError::Store(detail) => format!("crate `{crate_id}` store error: {detail}"),
    }
}

fn write_crate_log(dir: &Path, spec: &CrateSpec, input_digest: Digest, report: &Report) -> Result<(), String> {
    let mut text = String::new();
    let _ = writeln!(text, "input kind={} crate={} digest={input_digest}", AnalyseInput::NAME, spec.id);
    for run in &report.runs {
        let _ = writeln!(
            text,
            "ran program={} how={} input={} result={} wall_millis={} memory_bytes={}",
            run.role.word(),
            run.how.word(),
            run.input,
            run.result,
            run.wall_millis,
            run.memory_bytes
        );
    }
    let _ = writeln!(text, "emit-elapsed millis={}", report.emit_elapsed_millis);
    let ran = report.runs.iter().filter(|run| run.how != How::Memoized).count();
    let _ = writeln!(text, "runs={} ran={ran} memoized={}", report.runs.len(), report.runs.len() - ran);
    let log_path = dir.join(format!("{}.log", spec.id));
    fs::write(&log_path, text).map_err(|error| format!("cannot write {}: {error}", log_path.display()))?;
    let diagnostics = combined_diagnostics(report);
    if !diagnostics.is_empty() {
        let diag_path = dir.join(format!("{}.diagnostics", spec.id));
        let mut diag_text = diagnostics.join("\n");
        diag_text.push('\n');
        fs::write(&diag_path, diag_text).map_err(|error| format!("cannot write {}: {error}", diag_path.display()))?;
    }
    Ok(())
}

/// Runs every crate in `arguments.graph` in parallel, respecting dependency order and `--jobs`.
#[allow(clippy::too_many_lines, reason = "scheduler setup and thread scope stay readable together")]
pub fn run_graph(arguments: &GraphArguments) -> Result<(), String> {
    let started = Instant::now();
    let graph_text = fs::read_to_string(&arguments.graph)
        .map_err(|error| format!("cannot read {}: {error}", arguments.graph.display()))?;
    let base_dir = arguments.graph.parent().unwrap_or_else(|| Path::new("."));
    let graph = BuildGraph::parse(&graph_text, base_dir)?;

    let store = arguments.store.as_ref().map_or_else(Store::from_environment, Store::at);
    let programs_text = fs::read_to_string(&arguments.programs)
        .map_err(|error| format!("cannot read {}: {error}", arguments.programs.display()))?;
    let programs = Programs::parse(&programs_text, arguments.scratch.as_deref())
        .map_err(|error| format!("{}: {error}", arguments.programs.display()))?;

    let named_libraries = match (&arguments.libraries, &graph.sysroot_libraries) {
        (Some(hex), _) | (None, Some(hex)) => {
            Some(Digest::from_hex(hex).ok_or("--libraries is not a digest of 64 hex digits")?)
        }
        (None, None) => programs.libraries,
    };
    let base_libraries: LibrarySet = match named_libraries {
        Some(digest) => store.get_kind(Ref::new(digest)).map_err(|error| error.to_string())?,
        None => LibrarySet::default(),
    };

    if let Some(dir) = &arguments.log_dir {
        fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    }
    if let Some(dir) = &arguments.out_dir {
        fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    }

    let natives = build_natives(&store, &graph, arguments)?;
    let proc_macros = load_proc_macros(&store, &graph)?;
    let permits = Arc::new(Permits::new(arguments.jobs));

    let count = graph.crates.len();
    let mut remaining_deps = vec![0usize; count];
    let mut ready = BinaryHeap::new();
    for index in 0..count {
        let unique: BTreeSet<usize> = graph.dep_indices[index].iter().copied().collect();
        remaining_deps[index] = unique.len();
        if remaining_deps[index] == 0 {
            ready.push((graph.priority[index], Reverse(index)));
        }
    }

    let shared = Mutex::new(SchedulerState {
        remaining_deps,
        ready,
        packed: vec![None; count],
        completed: 0,
        ok_count: 0,
        failed: None,
    });
    let wake = Condvar::new();
    let workers = arguments.jobs.min(count).max(1);
    let context = RunContext {
        store: &store,
        programs: &programs,
        mode: arguments.mode,
        natives: &natives,
        permits: &permits,
        base_libraries: &base_libraries,
        proc_macros: &proc_macros,
        graph: &graph,
        log_dir: arguments.log_dir.as_deref(),
        out_dir: arguments.out_dir.as_deref(),
    };

    thread::scope(|scope| {
        for _ in 0..workers {
            let shared = &shared;
            let wake = &wake;
            let context = &context;
            let graph = &graph;

            scope.spawn(move || {
                loop {
                    let next_job = {
                        let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                        loop {
                            if guard.failed.is_some() || guard.completed == count {
                                return;
                            }
                            if let Some((_, Reverse(crate_index))) = guard.ready.pop() {
                                let mut transitive_libraries =
                                    Vec::with_capacity(graph.transitive_deps[crate_index].len());
                                for &dep_index in &graph.transitive_deps[crate_index] {
                                    if let Some(lib) = &guard.packed[dep_index] {
                                        transitive_libraries.push(lib.clone());
                                    }
                                }
                                let mut direct_meta = Vec::with_capacity(graph.crates[crate_index].deps.len());
                                for (dep, &dep_index) in
                                    graph.crates[crate_index].deps.iter().zip(&graph.dep_indices[crate_index])
                                {
                                    if let Some(lib) = &guard.packed[dep_index] {
                                        direct_meta.push((dep.extern_name.clone(), lib.metadata.digest()));
                                    }
                                }
                                break (crate_index, transitive_libraries, direct_meta);
                            }
                            guard = wake.wait(guard).unwrap_or_else(PoisonError::into_inner);
                        }
                    };

                    let (crate_index, transitive_libraries, direct_meta) = next_job;
                    let result = compile_graph_crate(context, crate_index, &transitive_libraries, &direct_meta);

                    let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    match result {
                        Ok(outcome) => {
                            let spec = &graph.crates[crate_index];
                            if outcome.detail.is_empty() {
                                println!(
                                    "crate id={} name={} status={} wall_millis={}",
                                    spec.id, spec.crate_name, outcome.status, outcome.wall_millis
                                );
                            } else {
                                println!(
                                    "crate id={} name={} status={} {} wall_millis={}",
                                    spec.id, spec.crate_name, outcome.status, outcome.detail, outcome.wall_millis
                                );
                            }
                            guard.packed[crate_index] = outcome.packed_library;
                            guard.completed += 1;
                            guard.ok_count += 1;
                            for &dependent in &graph.dependents[crate_index] {
                                guard.remaining_deps[dependent] -= 1;
                                if guard.remaining_deps[dependent] == 0 {
                                    guard.ready.push((graph.priority[dependent], Reverse(dependent)));
                                }
                            }
                            wake.notify_all();
                        }
                        Err(message) => {
                            if guard.failed.is_none() {
                                guard.failed = Some(message);
                            }
                            drop(guard);
                            wake.notify_all();
                            return;
                        }
                    }
                    drop(guard);
                }
            });
        }
    });

    let wall_millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (ok_count, failed) = {
        let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
        (guard.ok_count, guard.failed.clone())
    };
    if let Some(error) = failed {
        println!(
            "graph crates={count} ok={ok_count} failed={} jobs={} wall_millis={wall_millis}",
            count - ok_count,
            arguments.jobs
        );
        return Err(error);
    }
    println!("graph crates={count} ok={ok_count} failed=0 jobs={} wall_millis={wall_millis}", arguments.jobs);
    Ok(())
}
