//! Parallel DAG execution for `wasm-rustc-pipe graph`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::fmt::Write as _;
use std::fs;
use std::mem;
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
use wasm_rustc_run::{Cores, Mode};
use wasm_rustc_store::Store;

use crate::graph::{BuildGraph, CrateSpec};
use crate::natives::Available;
use crate::reactor::{Build, Ends, Finished, How, Packing, PipeError, Reactor, Report, Together};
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
    /// The most crates under analysis at once: as many as there are jobs, unless `--analyses` says fewer. A program
    /// under analysis holds a whole compiler in its memory, so a host short of memory may want fewer than it has
    /// cores. Fewer is slower where memory is not short: the crates that depend on nothing wait in line for an
    /// analysis while cores stand idle (jaq, 60 crates: about 1.5 s of 20 with four at once).
    pub analyses: usize,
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
        let mut analyses = None;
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
                "--analyses" => {
                    let raw = value(word)?;
                    let said = raw.parse::<usize>().ok().filter(|&count| count > 0);
                    analyses = Some(said.ok_or_else(|| format!("--analyses takes a positive integer, not `{raw}`"))?);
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
            analyses: analyses.unwrap_or(jobs).min(jobs),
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
    /// How many of each crate's direct dependencies have no library to compile it against yet.
    remaining_deps: Vec<usize>,
    /// `(priority, Reverse(crate_index))` so the deepest critical path runs first deterministically.
    ready: BinaryHeap<(usize, Reverse<usize>)>,
    /// Each library crate as the crates that use it are compiled against it, from when it compiled: it lists
    /// no objects, whether or not the crate has them by now.
    compiled: Vec<Option<Library>>,
    /// Each library crate as it was packed, with its objects, from when it finished.
    packed: Vec<Option<Library>>,
    /// Whether the crates that use each crate have been let start.
    released: Vec<bool>,
    completed: usize,
    ok_count: usize,
    failed: Option<String>,
}

impl SchedulerState {
    /// Lets the crates that use `crate_index` start, once: each is ready when the last of its dependencies has
    /// let it.
    fn release_dependents(&mut self, graph: &BuildGraph, crate_index: usize) {
        let already_released = mem::replace(&mut self.released[crate_index], true);
        if already_released {
            return;
        }
        for &dependent in &graph.dependents[crate_index] {
            self.remaining_deps[dependent] -= 1;
            if self.remaining_deps[dependent] == 0 {
                self.ready.push((graph.priority[dependent], Reverse(dependent)));
            }
        }
    }
}

/// One crate of the graph among the others, for its reactor.
struct AmongOthers<'a> {
    shared: &'a Mutex<SchedulerState>,
    wake: &'a Condvar,
    graph: &'a BuildGraph,
    crate_index: usize,
    /// When the build began, for the line that says when this crate compiled.
    began: Instant,
}

impl Together for AmongOthers<'_> {
    fn compiled(&self, library: Library) {
        let mut state = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        state.compiled[self.crate_index] = Some(library);
        state.release_dependents(self.graph, self.crate_index);
        drop(state);
        self.wake.notify_all();

        let spec = &self.graph.crates[self.crate_index];
        let at_millis = u64::try_from(self.began.elapsed().as_millis()).unwrap_or(u64::MAX);
        println!("compiled id={} name={} at_millis={at_millis}", spec.id, spec.crate_name);
    }

    fn with_objects(&self, set: LibrarySet) -> Result<LibrarySet, PipeError> {
        let libraries = &self.graph.transitive_deps[self.crate_index];
        let mut state = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if state.failed.is_some() {
                return Err(PipeError::Abandoned);
            }
            if let Some(with_objects) = with_objects_of(&set, libraries, &state.compiled, &state.packed) {
                return Ok(with_objects);
            }
            state = self.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// `set` with the objects of each crate of `libraries` that a crate was compiled against: none until every one
/// of them is packed. A library keeps its place in the set, which is how a link names it, and everything of its
/// entry but its code. `compiled` and `packed` are each crate of the graph as it was compiled against and as it
/// was packed.
fn with_objects_of(
    set: &LibrarySet,
    libraries: &[usize],
    compiled: &[Option<Library>],
    packed: &[Option<Library>],
) -> Option<LibrarySet> {
    let mut with_objects = set.clone();
    for &library in libraries {
        // A crate nothing was compiled against is none of the set's libraries.
        let Some(without_objects) = &compiled[library] else {
            continue;
        };
        let code = &packed[library].as_ref()?.code;
        let same_library = |entry: &&mut Library| {
            let same_metadata = entry.metadata.digest() == without_objects.metadata.digest();
            let same_name = entry.crate_name == without_objects.crate_name;
            same_metadata && same_name
        };
        if let Some(entry) = with_objects.libraries.iter_mut().find(same_library) {
            entry.code = code.clone();
        }
    }
    Some(with_objects)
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
    began: Instant,
    shared: &'a Mutex<SchedulerState>,
    wake: &'a Condvar,
    store: &'a Store,
    programs: &'a Programs,
    mode: Mode,
    natives: &'a Available,
    cores: &'a Arc<Cores>,
    analyses: &'a Arc<Cores>,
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
    let build = Build {
        cores: Arc::clone(context.cores),
        analyses: Arc::clone(context.analyses),
        wanted: context.graph.priority[crate_index],
    };
    let others = AmongOthers {
        shared: context.shared,
        wake: context.wake,
        graph: context.graph,
        crate_index,
        began: context.began,
    };
    let report =
        Reactor::new(context.store, context.programs.clone(), context.mode, input, ends, context.natives.clone())
            .in_build(build)
            .together_with(&others)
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
        PipeError::Abandoned => format!("crate `{crate_id}` abandoned: the build failed in another crate"),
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

/// How many threads drive crates for each core of the build. A crate's thread mostly waits: for a core, for the
/// threads that emit its units, for the objects of its libraries. So there are more of them than cores, and a
/// crate that becomes ready is not kept from waiting for a core in its turn by the crates under way.
const CRATE_THREADS_A_CORE: usize = 4;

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
    let cores = Cores::new(arguments.jobs);
    let analyses = Cores::new(arguments.analyses);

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
        compiled: vec![None; count],
        packed: vec![None; count],
        released: vec![false; count],
        completed: 0,
        ok_count: 0,
        failed: None,
    });
    let wake = Condvar::new();
    let workers = count.min(arguments.jobs.saturating_mul(CRATE_THREADS_A_CORE)).max(1);
    let context = RunContext {
        began: started,
        shared: &shared,
        wake: &wake,
        store: &store,
        programs: &programs,
        mode: arguments.mode,
        natives: &natives,
        cores: &cores,
        analyses: &analyses,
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
                                    if let Some(lib) = &guard.compiled[dep_index] {
                                        transitive_libraries.push(lib.clone());
                                    }
                                }
                                let mut direct_meta = Vec::with_capacity(graph.crates[crate_index].deps.len());
                                for (dep, &dep_index) in
                                    graph.crates[crate_index].deps.iter().zip(&graph.dep_indices[crate_index])
                                {
                                    if let Some(lib) = &guard.compiled[dep_index] {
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
                            // A library checked for its metadata alone has no objects to wait for, and is what
                            // the crates that use it are compiled against as it is packed.
                            if guard.compiled[crate_index].is_none() {
                                guard.compiled[crate_index].clone_from(&outcome.packed_library);
                            }
                            guard.packed[crate_index] = outcome.packed_library;
                            guard.completed += 1;
                            guard.ok_count += 1;
                            guard.release_dependents(graph, crate_index);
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

#[cfg(test)]
mod tests {
    use super::with_objects_of;
    use wasm_rustc_contracts::{Library, LibraryCode, LibrarySet, Ref};
    use wasm_rustc_digest::Digest;

    /// A library of this name with these objects, each named by what stands for its bytes.
    fn library(name: &str, objects: &[&str]) -> Library {
        let objects = objects.iter().map(|object| Ref::new(Digest::of(object.as_bytes()))).collect();
        Library {
            crate_name: name.to_owned(),
            extern_name: None,
            metadata: Ref::new(Digest::of(name.as_bytes())),
            code: LibraryCode::Objects { objects },
            source: None,
        }
    }

    #[test]
    fn a_link_takes_each_library_with_its_objects_once_every_one_has_them() {
        // Catches a crate linked with a library as it was compiled against it, which lists no objects (the module
        // comes out without the library's code); a link that goes ahead while a library is still being emitted;
        // and an entry moved, or stripped of its `--extern` name, as its objects are filled in (a link names its
        // libraries by their place in the set).
        let sysroot = library("core", &["an object of core"]);
        let direct = Library { extern_name: Some("first".to_owned()), ..library("first", &[]) };
        let set = LibrarySet { libraries: vec![sysroot.clone(), direct, library("second", &[])] };

        // The graph's crates: the two libraries, and the crate that links, which nothing is compiled against.
        let compiled = [Some(library("first", &[])), Some(library("second", &[])), None];
        let first = library("first", &["one", "two"]);
        let second = library("second", &["three"]);

        let one_still_emitted = [Some(first.clone()), None, None];
        assert_eq!(with_objects_of(&set, &[0, 1], &compiled, &one_still_emitted), None);

        let both_packed = [Some(first.clone()), Some(second.clone()), None];
        let Some(with_objects) = with_objects_of(&set, &[0, 1], &compiled, &both_packed) else {
            panic!("every library is packed")
        };
        let direct = Library { extern_name: Some("first".to_owned()), ..first };
        assert_eq!(with_objects.libraries, [sysroot, direct, second]);
    }
}
