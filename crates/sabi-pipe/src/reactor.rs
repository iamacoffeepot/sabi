//! Drives one crate from its analyse input to a linked module by the rules of `rules.rs`.
//!
//! The reactor holds a queue of artifacts that have appeared. For each it looks up the rule, runs the
//! program through `sabi-run`, and hands the result to the join for that program. A join may announce
//! more artifacts. The reactor ends when the queue is empty.

use crate::summary;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::mem;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use sabi_contracts::{
    AnalyseInput, AnalyseOutcome, AnalyseResult, CrateMetadata, Diagnostics, EmitOutcome, EmitResult, ErasedRef,
    Library, LibraryCode, LibrarySet, LinkDirectives, LinkInput, LinkLibraries, LinkOutcome, LinkOutput, LinkResult,
    Module, Object, OutputFile, Ref, UnitIr,
};
use sabi_digest::Digest;
use sabi_run::{Among, Cores, FaultReason, Mode, Outcome, Priority, Request};
use sabi_store::Store;

use crate::native;
use crate::natives::{self, Available};
use crate::request::{self, CrateEnd};
use crate::rules::{Programs, Role, Rule, Runs, rule_for};

/// The build a crate is part of: what the runs of its programs share with those of the build's other crates.
#[derive(Clone)]
pub struct Build {
    /// The build's cores. Every program run holds one while it runs, and a paused analysis runs its tasks on that
    /// one and on the idle ones.
    pub cores: Arc<Cores>,
    /// How many crates of the build are under analysis at once: an analysis holds one of these too. A program
    /// under analysis holds a whole compiler in its memory, and its tasks a part of one each.
    pub analyses: Arc<Cores>,
    /// How much the build waits on this crate: the greater, the sooner its runs are served.
    pub wanted: usize,
}

impl Build {
    /// A crate built alone: the cores are its own, and it has the one analysis.
    pub fn alone() -> Self {
        Self { cores: Cores::alone(), analyses: Cores::new(1), wanted: 0 }
    }

    /// A run of `role` for this crate among the build's runs. A link is served first: it is short and ends a
    /// crate. Then an analysis, which the crates that use this one wait for. Then an emit, which only a link waits
    /// for. Among runs of one kind, the crate the build waits on more is served first.
    fn among(&self, role: Role) -> Among {
        let rank = match role {
            Role::Link => 2,
            Role::Analyse => 1,
            Role::Emit => 0,
        };
        Among { cores: Arc::clone(&self.cores), priority: Priority::new(rank, self.wanted) }
    }
}

/// How a result came to be.
type EmitSlot = Mutex<Option<Result<(Digest, How, u64, u64), PipeError>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// The runner ran the program module.
    Transition,
    /// The runner answered from its log.
    Memoized,
    /// A native command ran outside the runner (`native.rs`); only analyse may.
    NativeOutsideRunner,
}

impl How {
    pub fn word(self) -> &'static str {
        match self {
            Self::Transition => "transition",
            Self::Memoized => "memoized",
            Self::NativeOutsideRunner => "native-outside-runner",
        }
    }
}

/// One program run the reactor asked for, as the run log would show it.
pub struct RunRecord {
    pub role: Role,
    pub input: Digest,
    pub result: Digest,
    pub how: How,
    pub wall_millis: u64,
    /// The bytes of linear memory the module had grown to when it ended (the run log's `memory_bytes`); 0 when
    /// no module ran (`Memoized`, `NativeOutsideRunner`).
    pub memory_bytes: u64,
}

#[derive(Debug)]
pub enum PipeError {
    /// A run produced nothing. Faults are never remembered, so the same command may be tried again.
    Fault {
        role: Role,
        input: Digest,
        reason: FaultReason,
        detail: String,
        /// The bytes of linear memory the module had grown to when it stopped, when the runner knows it.
        memory_bytes: Option<u64>,
    },
    /// The native command that stands in for analyse did not leave a result the contract accepts.
    Native { input: Digest, detail: String },
    /// The store could not be read or written.
    Store(String),
    /// The crate was waiting for another crate of its build, and the build failed there first.
    Abandoned,
}

/// What a crate built together with others tells them, and what it asks of them.
///
/// A library's metadata is whole when its analysis ends, and nothing compiled against a library reads its
/// objects (analyse shows the compiler an empty file under the library's name, and emit lowers one unit). So the
/// crates that use a library are compiled as soon as it has compiled, while its units are still being emitted,
/// and only a link waits for the objects.
pub trait Together: Sync {
    /// This crate compiled and is a library: `library` is what the others are compiled against from now on. It
    /// lists no objects, since none is made yet, and it lists none whenever another crate is compiled against
    /// it, so that what a crate is compiled against does not depend on how far its libraries had got.
    fn compiled(&self, library: Library);

    /// `set`, the libraries this crate was compiled against, each with the objects it came to have. Waits until
    /// every one of them has been emitted.
    ///
    /// # Errors
    ///
    /// [`PipeError::Abandoned`] when the build failed in another crate first.
    fn with_objects(&self, set: LibrarySet) -> Result<LibrarySet, PipeError>;
}

/// One thing emit could not lower, as `EmitResult` reports it.
pub struct RefusedItem {
    pub unit: Digest,
    /// Index into the unit's symbols, when one symbol was refused and not the whole unit.
    pub symbol: Option<u32>,
    pub message: String,
}

/// How the crate ended. A compile error, a refused unit and a link error are results, not errors of the
/// pipeline.
pub enum Finished {
    AnalyseFailed,
    /// rustc stopped early with no error (`--version`, `--print`, `--explain`, `--help`): what it had to
    /// say is the result's printed output, nothing was lowered, and natively no output file is written.
    Stopped,
    /// The crate compiled and the caller asked for analysis alone, or `--emit` asked for no code: no unit was
    /// announced.
    Analysed {
        units: usize,
    },
    /// A library crate: its metadata and objects joined the libraries it was packed with.
    Packed {
        library_set: Ref<LibrarySet>,
        objects: usize,
    },
    /// A library crate checked (`--emit=metadata`): its metadata alone joined the libraries it was compiled
    /// against, as native rustc's `.rmeta` (`LibraryCode::Metadata`). No unit was announced.
    PackedMetadata {
        library_set: Ref<LibrarySet>,
    },
    /// A library crate that names a `static` library the build was not given: nothing is packed, and the
    /// crate's diagnostics end with rustc's own error for it (`Report::pack_diagnostics`).
    PackFailed,
    /// A crate whose `--emit` asks for no `link`, or of no type the pipeline links or packs: every unit has its
    /// object and nothing follows.
    Emitted {
        /// Each unit with its object, in the order analyse listed the units.
        objects: Vec<UnitObject>,
    },
    /// Emit could not lower at least one unit, so nothing was linked.
    EmitRefused {
        refusals: Vec<RefusedItem>,
    },
    LinkFailed,
    Linked {
        module: Ref<Module>,
    },
}

/// One emitted unit and the object emit wrote for it.
pub struct UnitObject {
    pub unit: Ref<UnitIr>,
    pub object: Ref<Object>,
}

pub struct Report {
    pub runs: Vec<RunRecord>,
    /// Wall time from the start of the first emit run of each batch to the end of its last, summed over batches:
    /// the time emit took, where the runs' own `wall_millis` add up to more when they ran in parallel.
    pub emit_elapsed_millis: u64,
    pub finished: Finished,
    pub analyse_diagnostics: Vec<String>,
    /// What the pipeline itself wrote when it could not pack the crate, in rustc's words (`natives.rs`).
    pub pack_diagnostics: Vec<String>,
    pub link_diagnostics: Vec<String>,
    /// What the crate printed on standard output, as native rustc's process would have: analyse's
    /// text, then link's (`contracts/README.md`, "Printed output").
    pub standard_output: Vec<u8>,
    /// What it printed on standard error beside the diagnostics: analyse's text alone.
    pub standard_error: Vec<u8>,
    /// The files analyse's compiler wrote into its output directory (`AnalyseResult.outputs`).
    pub outputs: Vec<OutputFile>,
}

/// How far the crate goes.
pub enum Ends {
    /// As far as native rustc takes it (`request::crate_end`): by the `--emit` kinds, then by the crate types
    /// analyse resolved; a library is packed as `packing` says.
    AsRustc { packing: Packing, emit: Vec<String> },
    /// Nothing after analyse (`sabi-pipe --stop-after analyse`).
    Analysis,
}

/// Where a library crate goes: it is added to `libraries` under `crate_name`, and no program runs for it
/// (a library is a list, not a linked thing).
#[derive(Clone)]
pub struct Packing {
    pub libraries: Ref<LibrarySet>,
    pub crate_name: String,
}

/// What the crate's last join makes, decided when analyse says the crate's types.
enum End {
    /// A module, by the link program.
    Link(LinkOutput),
    /// A library for other crates to be compiled and linked against.
    Library(Packing),
    /// Nothing after emit: `--emit` asks for no `link`, or the crate has no type that is linked or packed.
    Objects,
}

/// What analyse said about a crate that compiled, kept until its last emit result arrives.
struct Compiled {
    end: End,
    metadata: Ref<CrateMetadata>,
    units: Vec<Ref<UnitIr>>,
    directives: LinkDirectives,
    /// The libraries rustc links the crate with, as indexes into the input's set, in link order.
    linked_libraries: Vec<u32>,
    /// The object that names what the link must take from the libraries, linked before the crate's own.
    symbols: Option<Ref<Object>>,
    /// The object of each unit emit lowered, by the unit's digest.
    objects: BTreeMap<Digest, Ref<Object>>,
    /// What emit refused, in the order the results arrived.
    refusals: Vec<RefusedItem>,
    /// How many distinct units have a result of either kind.
    answered: usize,
}

/// Where the crate is. Each state holds only what later joins need.
enum Stage {
    Analysing,
    Emitting(Box<Compiled>),
    Linking,
    Done(Finished),
}

pub struct Reactor<'a> {
    store: &'a Store,
    programs: Programs,
    mode: Mode,
    input: AnalyseInput,
    ends: Ends,
    /// The native libraries this build may name (`natives.rs`).
    natives: Available,
    build: Build,
    /// The crates this one is built together with: none for a crate built alone, which is packed and linked
    /// with the libraries of its input as they are.
    together: Option<&'a dyn Together>,
    waiting: VecDeque<ErasedRef>,
    stage: Stage,
    runs: Vec<RunRecord>,
    emit_elapsed_millis: u64,
    analyse_diagnostics: Vec<String>,
    pack_diagnostics: Vec<String>,
    link_diagnostics: Vec<String>,
    standard_output: Vec<u8>,
    standard_error: Vec<u8>,
    outputs: Vec<OutputFile>,
}

fn store_error(error: impl fmt::Display) -> PipeError {
    PipeError::Store(error.to_string())
}

/// The native analyse command on `input`, twice when the mode asks for the purity check.
fn run_native(
    store: &Store,
    command: &native::NativeAnalyse,
    mode: Mode,
    rule: &Rule,
    input: Digest,
) -> Result<(Digest, u64), PipeError> {
    let failed = |detail: String| PipeError::Native { input, detail };
    let first = native::run(store, command, input, rule.gives).map_err(failed)?;
    if mode != Mode::Twice {
        return Ok(first);
    }

    let second = native::run(store, command, input, rule.gives).map_err(failed)?;
    if first.0 != second.0 {
        return Err(failed(format!("impure: the first run gave {} and the second {}", first.0, second.0)));
    }
    Ok(first)
}

impl<'a> Reactor<'a> {
    pub fn new(
        store: &'a Store,
        programs: Programs,
        mode: Mode,
        input: AnalyseInput,
        ends: Ends,
        natives: Available,
    ) -> Self {
        Self {
            store,
            programs,
            mode,
            input,
            ends,
            natives,
            build: Build::alone(),
            together: None,
            waiting: VecDeque::new(),
            stage: Stage::Analysing,
            runs: Vec::new(),
            emit_elapsed_millis: 0,
            analyse_diagnostics: Vec::new(),
            pack_diagnostics: Vec::new(),
            link_diagnostics: Vec::new(),
            standard_output: Vec::new(),
            standard_error: Vec::new(),
            outputs: Vec::new(),
        }
    }

    /// Builds this crate as part of `build`: its program runs take the build's cores.
    pub fn in_build(mut self, build: Build) -> Self {
        self.build = build;
        self
    }

    /// Builds this crate together with `others`: they are told when it has compiled, and its link takes the
    /// objects of its libraries from them.
    pub fn together_with(mut self, others: &'a dyn Together) -> Self {
        self.together = Some(others);
        self
    }

    /// Announces the crate's analyse input and reacts until nothing is waiting.
    pub fn drive(mut self) -> Result<Report, PipeError> {
        let root = self.store.put_kind(&self.input).map_err(store_error)?;
        self.waiting.push_back(root.erase());
        while let Some(appeared) = self.waiting.pop_front() {
            let Some(rule) = rule_for(appeared.tag) else {
                continue;
            };
            match rule.role {
                Role::Analyse => {
                    let result = self.run(rule, appeared.digest)?;
                    self.analysed(Ref::new(result))?;
                }
                Role::Emit => {
                    let mut units = vec![appeared.digest];
                    while let Some(next) = self.waiting.front() {
                        if rule_for(next.tag).is_some_and(|next_rule| next_rule.role == Role::Emit) {
                            units.push(self.waiting.pop_front().map_or(appeared.digest, |item| item.digest));
                        } else {
                            break;
                        }
                    }
                    let results = self.run_emit_batch(rule, &units)?;
                    for (unit_digest, result_digest) in results {
                        self.emitted(unit_digest, Ref::new(result_digest))?;
                    }
                }
                Role::Link => {
                    let result = self.run(rule, appeared.digest)?;
                    self.linked(Ref::new(result))?;
                }
            }
        }

        match self.stage {
            Stage::Done(finished) => Ok(Report {
                runs: self.runs,
                emit_elapsed_millis: self.emit_elapsed_millis,
                finished,
                analyse_diagnostics: self.analyse_diagnostics,
                pack_diagnostics: self.pack_diagnostics,
                link_diagnostics: self.link_diagnostics,
                standard_output: self.standard_output,
                standard_error: self.standard_error,
                outputs: self.outputs,
            }),
            _ => Err(PipeError::Store("the reactor has nothing waiting but the crate is not finished".to_string())),
        }
    }

    /// Runs a batch of independent `emit` units in parallel, recording results in input order.
    fn run_emit_batch(&mut self, rule: &Rule, units: &[Digest]) -> Result<Vec<(Digest, Digest)>, PipeError> {
        let started = Instant::now();
        let results = self.run_emit_units(rule, units);
        self.emit_elapsed_millis += u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        results
    }

    fn run_emit_units(&mut self, rule: &Rule, units: &[Digest]) -> Result<Vec<(Digest, Digest)>, PipeError> {
        if units.len() <= 1 {
            let mut out = Vec::with_capacity(units.len());
            for &unit in units {
                let result = self.run(rule, unit)?;
                out.push((unit, result));
            }
            return Ok(out);
        }

        let Runs::Module(program) = self.programs.runs(Role::Emit) else {
            let mut out = Vec::with_capacity(units.len());
            for &unit in units {
                let result = self.run(rule, unit)?;
                out.push((unit, result));
            }
            return Ok(out);
        };

        let store = self.store;
        let mode = self.mode;
        // A thread to a unit, and no more than there are cores: each waits for its core inside the run.
        let among = &self.build.among(Role::Emit);
        let max_workers = among.cores.limit().min(units.len());
        let next_index = AtomicUsize::new(0);
        let slots: Vec<EmitSlot> = (0..units.len()).map(|_| Mutex::new(None)).collect();

        thread::scope(|scope| {
            for _ in 0..max_workers {
                let next_index = &next_index;
                let slots = &slots;
                scope.spawn(move || {
                    loop {
                        let index = next_index.fetch_add(1, Ordering::Relaxed);
                        if index >= units.len() {
                            break;
                        }
                        let input = units[index];
                        let outcome = run_module_with(store, program, rule, mode, input, among);
                        if let Ok(mut guard) = slots[index].lock() {
                            *guard = Some(outcome);
                        }
                    }
                });
            }
        });

        let mut results = Vec::with_capacity(units.len());
        for (index, slot) in slots.into_iter().enumerate() {
            let outcome = slot
                .into_inner()
                .ok()
                .flatten()
                .ok_or_else(|| PipeError::Store("emit worker exited without storing a result".to_string()))??;
            let (result, how, wall_millis, memory_bytes) = outcome;
            let input = units[index];
            self.runs.push(RunRecord { role: Role::Emit, input, result, how, wall_millis, memory_bytes });
            results.push((input, result));
        }
        Ok(results)
    }

    fn run(&mut self, rule: &Rule, input: Digest) -> Result<Digest, PipeError> {
        let among = self.build.among(rule.role);
        let _one_of_the_analyses = match rule.role {
            Role::Analyse => Some(self.build.analyses.take(among.priority)),
            Role::Emit | Role::Link => None,
        };
        let (result, how, wall_millis, memory_bytes) = match self.programs.runs(rule.role) {
            Runs::Module(program) => run_module_with(self.store, program, rule, self.mode, input, &among)?,
            Runs::Native(command) => {
                // A command outside the runner takes its core here, as the runner takes one for a module.
                let _core = among.cores.take(among.priority);
                let (result, wall_millis) = run_native(self.store, command, self.mode, rule, input)?;
                (result, How::NativeOutsideRunner, wall_millis, 0)
            }
        };
        self.runs.push(RunRecord { role: rule.role, input, result, how, wall_millis, memory_bytes });
        Ok(result)
    }

    fn diagnostics(&self, reference: Ref<Diagnostics>) -> Result<Vec<String>, PipeError> {
        Ok(self.store.get_kind(reference).map_err(store_error)?.items)
    }

    /// Join: an analyse result announces each unit, or ends the crate when it did not compile.
    fn analysed(&mut self, reference: Ref<AnalyseResult>) -> Result<(), PipeError> {
        let result = self.store.get_kind(reference).map_err(store_error)?;
        self.analyse_diagnostics = self.diagnostics(result.diagnostics)?;
        self.standard_output = self.store.get_kind(result.standard_output).map_err(store_error)?.0;
        self.standard_error = self.store.get_kind(result.standard_error).map_err(store_error)?.0;
        self.outputs.clone_from(&result.outputs);
        let (packing, emit) = match &self.ends {
            Ends::AsRustc { packing, emit } => (packing.clone(), emit.clone()),
            Ends::Analysis => {
                self.stage = match result.outcome {
                    AnalyseOutcome::Failed {} => Stage::Done(Finished::AnalyseFailed),
                    AnalyseOutcome::Stopped {} => Stage::Done(Finished::Stopped),
                    AnalyseOutcome::Compiled { units, .. } => Stage::Done(Finished::Analysed { units: units.len() }),
                };
                return Ok(());
            }
        };
        match result.outcome {
            AnalyseOutcome::Failed {} => self.stage = Stage::Done(Finished::AnalyseFailed),
            AnalyseOutcome::Stopped {} => self.stage = Stage::Done(Finished::Stopped),
            AnalyseOutcome::Compiled { metadata, units, link, crate_types, linked_libraries, symbols } => {
                let end = match request::crate_end(&crate_types, &emit) {
                    CrateEnd::Analysis => {
                        self.stage = Stage::Done(Finished::Analysed { units: units.len() });
                        return Ok(());
                    }
                    CrateEnd::Metadata => {
                        let library_set = self.pack(&packing, metadata, LibraryCode::Metadata {})?;
                        self.stage = Stage::Done(Finished::PackedMetadata { library_set });
                        return Ok(());
                    }
                    CrateEnd::Module(output) => End::Link(output),
                    CrateEnd::Library => {
                        if let Some(others) = self.together {
                            let no_objects_yet = LibraryCode::Objects { objects: Vec::new() };
                            others.compiled(self.library(&packing, metadata, no_objects_yet));
                        }
                        End::Library(packing)
                    }
                    CrateEnd::Objects => End::Objects,
                };
                for unit in &units {
                    self.waiting.push_back(unit.erase());
                }
                self.stage = Stage::Emitting(Box::new(Compiled {
                    end,
                    metadata,
                    units,
                    directives: link,
                    linked_libraries,
                    symbols,
                    objects: BTreeMap::new(),
                    refusals: Vec::new(),
                    answered: 0,
                }));
                self.announce_link_when_complete()?;
            }
        }
        Ok(())
    }

    /// Join: an emit result is kept under its unit; the crate's last one announces the link input, or
    /// ends the crate when any unit was refused.
    fn emitted(&mut self, unit: Digest, reference: Ref<EmitResult>) -> Result<(), PipeError> {
        let result = self.store.get_kind(reference).map_err(store_error)?;
        if let Stage::Emitting(compiled) = &mut self.stage {
            compiled.answered += 1;
            match result.outcome {
                EmitOutcome::Emitted { object } => {
                    compiled.objects.insert(unit, object);
                }
                EmitOutcome::Refused { refusals } => {
                    let items = refusals.into_iter().map(|refusal| RefusedItem {
                        unit,
                        symbol: refusal.symbol,
                        message: refusal.message,
                    });
                    compiled.refusals.extend(items);
                }
            }
        }
        self.announce_link_when_complete()
    }

    fn announce_link_when_complete(&mut self) -> Result<(), PipeError> {
        let Stage::Emitting(compiled) = &mut self.stage else {
            return Ok(());
        };
        // Two units with the same bytes are one artifact: it appears once in the queue per mention, and the
        // second run is answered from the log, so every mention is still answered.
        let every_unit_is_answered = compiled.answered == compiled.units.len();
        if !every_unit_is_answered {
            return Ok(());
        }
        if !compiled.refusals.is_empty() {
            let refusals = mem::take(&mut compiled.refusals);
            self.stage = Stage::Done(Finished::EmitRefused { refusals });
            return Ok(());
        }

        let mut objects: Vec<Ref<Object>> =
            compiled.units.iter().filter_map(|unit| compiled.objects.get(&unit.digest()).copied()).collect();
        let output = match &compiled.end {
            End::Link(output) => *output,
            End::Library(Packing { libraries, crate_name }) => {
                // A `static` library the crate names rides in the packed crate, as in an `.rlib`.
                match self.natives.for_pack(&compiled.directives.native_libraries) {
                    Ok(bundled) => objects.extend(bundled),
                    Err(missing) => {
                        let message = natives::missing_static_library(&missing);
                        self.pack_diagnostics = vec![summary::line("error", &message)];
                        self.stage = Stage::Done(Finished::PackFailed);
                        return Ok(());
                    }
                }
                let packed = objects.len();
                let packing = Packing { libraries: *libraries, crate_name: crate_name.clone() };
                let metadata = compiled.metadata;
                let library_set = self.pack(&packing, metadata, LibraryCode::Objects { objects })?;
                self.stage = Stage::Done(Finished::Packed { library_set, objects: packed });
                return Ok(());
            }
            End::Objects => {
                let objects = compiled
                    .units
                    .iter()
                    .filter_map(|unit| {
                        let object = *compiled.objects.get(&unit.digest())?;
                        Some(UnitObject { unit: *unit, object })
                    })
                    .collect();
                self.stage = Stage::Done(Finished::Emitted { objects });
                return Ok(());
            }
        };

        // A link reads only each library's name and objects, so its input cites that much of the set and no more:
        // the crates analyse says rustc links, in rustc's order. A crate built together with its libraries was
        // compiled against them before they had objects, and waits for those here.
        let library_set = self.store.get_kind(self.input.libraries).map_err(store_error)?;
        let library_set = match self.together {
            Some(others) => others.with_objects(library_set)?,
            None => library_set,
        };
        let linked = LinkLibraries::of(&library_set, &compiled.linked_libraries)
            .map_err(|unlinkable| store_error(format!("analyse links {unlinkable}")))?;
        let libraries = self.store.put_kind(&linked).map_err(store_error)?;

        objects.splice(0..0, compiled.symbols);
        let named = self.natives.for_link(&compiled.directives.native_libraries);
        let link_input = LinkInput {
            output,
            objects,
            libraries,
            directives: compiled.directives.clone(),
            options: self.input.options,
            native: self.natives.for_every_link(),
            named_native: named.named,
            missing_native: named.missing,
        };
        let reference = self.store.put_kind(&link_input).map_err(store_error)?;
        self.waiting.push_back(reference.erase());
        self.stage = Stage::Linking;
        Ok(())
    }

    /// The set `packing` names with this crate added under its name: its metadata, `code`, and its source, so that a
    /// diagnostic of a crate that uses this one may quote this crate's text.
    fn pack(
        &self,
        packing: &Packing,
        metadata: Ref<CrateMetadata>,
        code: LibraryCode,
    ) -> Result<Ref<LibrarySet>, PipeError> {
        let library = self.library(packing, metadata, code);
        let mut set = self.store.get_kind(packing.libraries).map_err(store_error)?;
        set.libraries.push(library);
        set.libraries.sort_by_key(|library| (library.crate_name.clone().into_bytes(), library.metadata.digest()));
        self.store.put_kind(&set).map_err(store_error)
    }

    /// This crate as a library of `packing`'s name, with `code`.
    fn library(&self, packing: &Packing, metadata: Ref<CrateMetadata>, code: LibraryCode) -> Library {
        Library {
            crate_name: packing.crate_name.clone(),
            extern_name: None,
            metadata,
            code,
            source: Some(self.input.source),
        }
    }

    /// Join: a link result ends the crate.
    fn linked(&mut self, reference: Ref<LinkResult>) -> Result<(), PipeError> {
        let result = self.store.get_kind(reference).map_err(store_error)?;
        self.link_diagnostics = self.diagnostics(result.diagnostics)?;
        let printed = self.store.get_kind(result.standard_output).map_err(store_error)?.0;
        self.standard_output.extend(printed);
        let finished = match result.outcome {
            LinkOutcome::Failed {} => Finished::LinkFailed,
            LinkOutcome::Linked { module } => Finished::Linked { module },
        };
        self.stage = Stage::Done(finished);
        Ok(())
    }
}

/// Runs the module `program` on `input` as one of a build's runs: the result, how it was had, its wall time and
/// the memory the module grew to.
fn run_module_with(
    store: &Store,
    program: Digest,
    rule: &Rule,
    mode: Mode,
    input: Digest,
    among: &Among,
) -> Result<(Digest, How, u64, u64), PipeError> {
    let request = Request { program, input, result_kind: rule.gives, fuel: None, memory_limit_bytes: None };
    match sabi_run::run_among(store, &request, mode, among) {
        Outcome::Transition { result, wall_millis, memory_bytes } => {
            Ok((result, How::Transition, wall_millis, memory_bytes))
        }
        Outcome::Memoized { result } => Ok((result, How::Memoized, 0, 0)),
        Outcome::Fault(fault) => Err(PipeError::Fault {
            role: rule.role,
            input,
            reason: fault.reason,
            detail: fault.detail,
            memory_bytes: fault.memory_bytes,
        }),
    }
}
