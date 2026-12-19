//! Folds identical functions in a linked WASM module and writes every number in its code at its shortest length.
//!
//! The pipeline compiles each `#[inline]` function and generic instance as a copy in every codegen unit that uses
//! it, and the linker keeps every copy; it also patches each relocated index or address in place, at the five bytes
//! the object reserved for it. This pass runs on the linker's output. It folds functions that are the same (equal
//! bodies of the same type, once each direct callee is compared by its class in turn: a fixed-point congruence, as
//! lld's `--icf`), sends their callers to one copy, and writes every body again with its numbers at their shortest.
//!
//! - **No function pointer changes.** A function pointer is a slot of the table, not a function: the element
//!   segments fill the slots and code names a slot by its number. Folding keeps every slot where it was and only
//!   writes the survivor into the slots of the functions folded into it, so two pointers compare as they did before,
//!   and a call through either runs the same code. A function whose identity can be seen another way is kept as
//!   itself: an exported function, the start function, a function named by `ref.func`, and every function of an
//!   element segment that is not active or of a table the module imports or exports. Such a function takes the
//!   copies of its class that are not kept as themselves.
//! - **No pass over debug information.** Folding and shorter numbers move code, and DWARF records code offsets, so a
//!   module with any `.debug_*` section is handed on as it came.
//! - **The `name` section stays consistent.** Callers of a folded function now call the one kept, the kept function
//!   keeps its name and the folded ones' names go.
//! - **Deterministic.** Each class keeps its lowest-indexed function and the kept functions keep their order, so the
//!   same module always gives the same bytes.
//!
//! Anything the pass does not know how to read (an opcode, a custom section, an element segment of expressions) makes
//! it hand the module on as it came.
//!
//! Before the first fold, a call through a table slot that is a constant is made direct (`direct.rs`). Last, blocks
//! nothing branches to are unwrapped (`blocks.rs`).
//!
//! Between the fold and step 11's rounds the module is carried as its read templates (`module.rs`): its bodies are
//! read once and it is written once, with the bytes it had when each pass wrote it and the next read it again.
//!
//! Each pass here, and each separable part of one, has a switch a link can turn off alone (`switches.rs`).

mod blocks;
mod body;
mod classes;
mod direct;
mod inline;
mod leb;
mod module;
mod profile;
mod sections;
mod switches;

pub use profile::Profile;
pub use switches::Limit;
pub use switches::Switch;
pub use switches::Switches;

use body::Reference;
use body::Template;
use classes::Candidate;
use inline::Validation;
use module::Module;
use sections::Section;
use std::fmt;
use wasmparser::BinaryReader;
use wasmparser::GlobalSectionReader;
use wasmparser::ImportSectionReader;
use wasmparser::Operator;
use wasmparser::TypeRef;
use wasmparser::Validator;
use wasmparser::WasmFeatures;

/// What the pass did with one module.
pub enum Folded {
    Rewritten {
        module: Vec<u8>,
        report: Report,
    },
    /// The module is handed on as it came.
    Kept(Refusal),
}

/// Why the pass left a module as it came.
#[derive(Debug)]
pub enum Refusal {
    /// The module carries DWARF.
    DebugInformation,
    /// Something in it the pass does not read.
    Unsupported(String),
}

impl Refusal {
    fn unsupported(why: impl Into<String>) -> Self {
        Refusal::Unsupported(why.into())
    }
}

impl From<wasmparser::BinaryReaderError> for Refusal {
    fn from(error: wasmparser::BinaryReaderError) -> Self {
        Refusal::Unsupported(error.to_string())
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::DebugInformation => formatter.write_str("the module carries debug information"),
            Refusal::Unsupported(why) => write!(formatter, "not read: {why}"),
        }
    }
}

/// What a rewrite removed.
pub struct Report {
    /// Defined functions before the pass.
    pub functions: usize,
    pub functions_removed: usize,
    /// Classes of more than one function.
    pub classes_folded: usize,
    /// The removed functions' bodies, with their size prefixes, as the linker wrote them.
    pub removed_code_bytes: usize,
    /// What the rest of the code section lost: each kept body's numbers at their shortest and its callees
    /// renumbered.
    pub compacted_code_bytes: usize,
    /// How many times the partition was refined before it stopped changing.
    pub rounds: usize,
}

/// The module with its identical functions folded and its numbers at their shortest, or the module as it came when
/// the pass does not apply. `switches` are the link's: a pass or a part it turned off does not run.
#[must_use]
pub fn folded(module: Vec<u8>, switches: Switches) -> Vec<u8> {
    folded_by(module, switches, &Profile::none())
}

/// [`folded`], with step 11 guided by `profile`: what ran when the program was last measured (`profile.rs`). The
/// profile reaches only what is taken into which caller, so the module does what it does without one, and the same
/// module, switches and profile always give the same bytes.
#[must_use]
pub fn folded_by(module: Vec<u8>, switches: Switches, profile: &Profile) -> Vec<u8> {
    let Ok(passed) = fold_and_inline(&module, switches, profile, Validation::Rewritten) else {
        return module;
    };
    let unwrap = switches.on(Switch::UnwrapBlocks);

    // Written once with its blocks unwrapped as each body is written, and checked once: the bytes the steps below
    // give whenever the module written without unwrapping is valid, for one write and one check fewer.
    if unwrap && let Ok(written) = passed.carried.emitted_through(Through::Unwrapped) {
        let unchecked = !passed.inlined && written.removed_blocks == 0;
        if unchecked || valid(&written.module) {
            return written.module;
        }
    }

    let Ok(written) = passed.carried.emitted_through(Through::Module) else {
        return module;
    };
    let checked = !passed.inlined || valid(&written.module);
    let mut current = match checked {
        true => written.module,
        // The rounds checked each body they rewrote and left the module invalid all the same: run them again, each
        // checking its whole module as written, as they did before the module was carried between them.
        false => match fold_and_inline(&module, switches, profile, Validation::Every) {
            Ok(passed) => match passed.carried.emitted_through(Through::Module) {
                Ok(written) => written.module,
                Err(_) => return module,
            },
            Err(_) => return module,
        },
    };
    if unwrap {
        current = blocks::unwrapped(&current).ok().flatten().unwrap_or(current);
    }
    current
}

/// The module after the fold and step 11's rounds, carried and not yet written, and whether a round took anything.
struct Passed<'a> {
    carried: Module<'a>,
    inlined: bool,
}

/// The module read once, folded, then with small callees taken into their callers and folded again, round after
/// round until a round takes nothing or the rounds (`inline_rounds`) are spent.
fn fold_and_inline<'a>(
    module: &'a [u8],
    switches: Switches,
    profile: &Profile,
    validation: Validation,
) -> Result<Passed<'a>, Refusal> {
    let mut carried = Module::read(module)?;
    carried.heat_by(profile, switches)?;
    if switches.on(Switch::DirectCalls) {
        carried.direct_calls()?;
    }
    carried.fold(switches);

    let rounds = match switches.on(Switch::Inline) {
        true => switches.limit(Limit::InlineRounds),
        false => 0,
    };
    let mut inlined = false;
    for round in 0..rounds {
        let limits = inline::Limits::of_round(switches, round);
        let Ok(Some(taken)) = inline::optimize(&carried, limits, validation) else {
            break;
        };
        carried.take(taken);
        carried.fold(switches);
        inlined = true;
    }
    Ok(Passed { carried, inlined })
}

/// Whether the module is valid WASM.
fn valid(module: &[u8]) -> bool {
    Validator::new_with_features(WasmFeatures::default()).validate_all(module).is_ok()
}

/// Runs the pass on one module, with every switch on.
#[must_use]
pub fn fold(module: &[u8]) -> Folded {
    fold_with(module, Switches::default())
}

/// Runs the pass on one module as the link's switches say.
#[must_use]
pub fn fold_with(module: &[u8], switches: Switches) -> Folded {
    match rewrite(module, switches) {
        Ok((module, report)) => Folded::Rewritten { module, report },
        Err(refusal) => Folded::Kept(refusal),
    }
}

/// A module read for the pass.
pub(crate) struct Read<'a> {
    pub(crate) sections: Vec<Section<'a>>,
    pub(crate) imported: usize,
    /// Each defined function's type index.
    pub(crate) types: Vec<u32>,
    /// Each defined function's body, written again.
    pub(crate) templates: Vec<Template>,
    /// For every function, imports first: whether something besides a direct call reaches it (an export, the start
    /// function, an element segment, `ref.func`), so it is not removed when no call is left.
    pub(crate) pinned: Vec<bool>,
    /// For every function, imports first: whether its identity can be seen besides through a table slot, so it is
    /// kept as itself and never folded into another.
    pub(crate) kept_as_itself: Vec<bool>,
}

/// What names a function outside the code: in the numbering of the module the sections were read from.
pub(crate) struct Roots {
    /// Exports, the start function, the functions of segments that are not active, and every segment's when a table
    /// is imported or exported: each is kept as itself.
    identities: Vec<u32>,
    /// The functions of the other segments: a table slot is all that names them.
    slotted: Vec<u32>,
}

impl Roots {
    /// The roots with each function at the number `number` gives it.
    pub(crate) fn renumbered(&self, number: impl Fn(u32) -> u32) -> Roots {
        Roots {
            identities: self.identities.iter().map(|function| number(*function)).collect(),
            slotted: self.slotted.iter().map(|function| number(*function)).collect(),
        }
    }
}

/// For every one of `total` functions: whether something besides a direct call reaches it, and whether its identity
/// can be seen besides through a table slot (`Read::pinned`, `Read::kept_as_itself`).
pub(crate) fn pins(total: usize, roots: &Roots, templates: &[Template]) -> (Vec<bool>, Vec<bool>) {
    let cuts = templates.iter().flat_map(|template| &template.cuts);
    let addresses = cuts.filter(|cut| cut.reference == Reference::Address).map(|cut| cut.function);
    let mut pinned = vec![false; total];
    let mut kept_as_itself = vec![false; total];
    for function in roots.identities.iter().copied().chain(addresses) {
        pinned[function as usize] = true;
        kept_as_itself[function as usize] = true;
    }
    for function in &roots.slotted {
        pinned[*function as usize] = true;
    }
    (pinned, kept_as_itself)
}

/// The fold's numbering of a module (each function folded into another takes its survivor's number), and the
/// partition it came from.
pub(crate) fn folding(read: &Read<'_>, switches: Switches) -> (Numbering, classes::Partition) {
    // With slots not folding, every function something other than a call reaches is kept as itself.
    let kept_as_itself = match switches.on(Switch::FoldSlots) {
        true => &read.kept_as_itself,
        false => &read.pinned,
    };
    let candidates: Vec<Candidate<'_>> = (0..read.types.len())
        .map(|index| Candidate {
            type_index: read.types[index],
            template: &read.templates[index],
            kept_as_itself: kept_as_itself[read.imported + index],
        })
        .collect();
    // With the fold off every function is a class of its own: all are kept, and the bodies are still written again.
    let partition = match switches.on(Switch::Fold) {
        true => classes::partition(read.imported, &candidates),
        false => classes::Partition { survivors: (0..candidates.len()).collect(), rounds: 0 },
    };
    let survivors = &partition.survivors;

    // Imports keep their numbers; kept functions are numbered in their old order; a folded one takes its survivor's.
    let total = read.imported + survivors.len();
    let mut kept = vec![true; total];
    let mut renumbered: Vec<u32> = (0..total as u32).collect();
    let mut next = read.imported as u32;
    for (index, survivor) in survivors.iter().enumerate() {
        kept[read.imported + index] = *survivor == index;
        if *survivor == index {
            renumbered[read.imported + index] = next;
            next += 1;
        }
    }
    for (index, survivor) in survivors.iter().enumerate() {
        renumbered[read.imported + index] = renumbered[read.imported + survivor];
    }
    (Numbering { kept, renumbered }, partition)
}

fn rewrite(module: &[u8], switches: Switches) -> Result<(Vec<u8>, Report), Refusal> {
    let (read, _, written_bytes) = read_measured(module)?;
    let (numbering, partition) = folding(&read, switches);
    let survivors = &partition.survivors;
    let kept = &numbering.kept;

    let Written { module: rewritten, code_bytes_before, code_bytes_after, .. } =
        emit(&read.parts(), &numbering, &numbering, Through::Module)?;

    let removed: Vec<usize> = (0..survivors.len()).filter(|index| !kept[read.imported + index]).collect();
    let removed_code_bytes: usize = removed.iter().map(|index| written_bytes[*index]).sum();
    let mut members = vec![0usize; survivors.len()];
    for survivor in survivors {
        members[*survivor] += 1;
    }
    let report = Report {
        functions: survivors.len(),
        functions_removed: removed.len(),
        classes_folded: members.iter().filter(|count| **count > 1).count(),
        removed_code_bytes,
        compacted_code_bytes: code_bytes_before.saturating_sub(code_bytes_after + removed_code_bytes),
        rounds: partition.rounds,
    };
    Ok((rewritten, report))
}

#[cfg(test)]
pub(crate) fn read(module: &[u8]) -> Result<Read<'_>, Refusal> {
    read_measured(module).map(|(read, _, _)| read)
}

/// The module read, what names its functions outside the code, and each body's size with its size prefix as the
/// linker wrote it.
pub(crate) fn read_measured(module: &[u8]) -> Result<(Read<'_>, Roots, Vec<usize>), Refusal> {
    let sections = sections::sections(module)?;
    let mut imported = 0;
    let mut types = Vec::new();
    let mut templates = Vec::new();
    let mut written_bytes = Vec::new();
    // Every function index outside a call, and every index the `name` section names, to check against the count.
    // Those in a table slot are kept apart: they are kept as themselves only when the slot is not all that names them.
    let mut identities = Vec::new();
    let mut slotted = Vec::new();
    let mut unslotted = Vec::new();
    let mut tables_shared = false;
    let mut named = Vec::new();
    for section in &sections {
        match section.id {
            sections::CUSTOM => named.extend(custom_section_names(section.payload)?),
            sections::IMPORT => (imported, tables_shared) = imports(section)?,
            sections::FUNCTION => types = sections::function_types(section.payload)?,
            sections::GLOBAL => no_function_in_globals(section)?,
            sections::EXPORT => {
                let exports = sections::exports(section.payload)?;
                tables_shared |= exports.iter().any(|export| export.kind == sections::Export::TABLE);
                let functions = exports.iter().filter(|export| export.kind == sections::Export::FUNCTION);
                identities.extend(functions.map(|export| export.index));
            }
            sections::START => identities.push(sections::start(section.payload)?),
            sections::ELEMENT => {
                for segment in sections::elements(section.payload)? {
                    match segment.active {
                        true => slotted.extend(segment.functions),
                        false => unslotted.extend(segment.functions),
                    }
                }
            }
            sections::CODE => (templates, written_bytes) = code(section.payload)?,
            id if sections::COPIED.contains(&id) => {}
            id => return Err(Refusal::unsupported(format!("section {id}"))),
        }
    }

    let total = imported + types.len();
    if templates.len() != types.len() {
        return Err(Refusal::unsupported("the function and code sections differ in length"));
    }
    identities.extend(unslotted);
    if tables_shared {
        identities.append(&mut slotted);
    }
    // Every index a cut holds, the addresses taken included.
    let callees = templates.iter().flat_map(|template| &template.cuts).map(|cut| cut.function);
    let every_index_in_range =
        identities.iter().chain(&slotted).copied().chain(named).chain(callees).all(|index| (index as usize) < total);
    if !every_index_in_range {
        return Err(Refusal::unsupported("a function index past the last function"));
    }

    let roots = Roots { identities, slotted };
    let (pinned, kept_as_itself) = pins(total, &roots, &templates);
    Ok((Read { sections, imported, types, templates, pinned, kept_as_itself }, roots, written_bytes))
}

/// Checks a custom section is one the pass may rewrite or copy, and returns the function indices it names.
fn custom_section_names(payload: &[u8]) -> Result<Vec<u32>, Refusal> {
    const COPIED: [&[u8]; 2] = [b"producers", b"target_features"];
    let (name, contents) = sections::custom(payload)?;
    if name.starts_with(b".debug") {
        return Err(Refusal::DebugInformation);
    }
    if name == b"name" {
        let subsections = sections::names(contents)?;
        let indices = subsections.iter().flat_map(|subsection| match subsection {
            sections::Names::Functions(entries) | sections::Names::PerFunction(_, entries) => entries.as_slice(),
            sections::Names::Other(..) => &[],
        });
        return Ok(indices.map(|(function, _)| *function).collect());
    }
    if !COPIED.contains(&name) {
        return Err(Refusal::unsupported(format!("custom section {}", String::from_utf8_lossy(name))));
    }
    Ok(Vec::new())
}

/// How many functions the module imports, and whether it imports a table.
fn imports(section: &Section<'_>) -> Result<(usize, bool), Refusal> {
    let reader = ImportSectionReader::new(BinaryReader::new(section.payload, section.offset as u64))?;
    let mut functions = 0;
    let mut table = false;
    for import in reader.into_imports() {
        let ty = import?.ty;
        functions += usize::from(matches!(ty, TypeRef::Func(_) | TypeRef::FuncExact(_)));
        table |= matches!(ty, TypeRef::Table(_));
    }
    Ok((functions, table))
}

/// A global initialised with `ref.func` takes a function's address where the pass does not rewrite it.
fn no_function_in_globals(section: &Section<'_>) -> Result<(), Refusal> {
    let reader = GlobalSectionReader::new(BinaryReader::new(section.payload, section.offset as u64))?;
    for global in reader {
        let mut operators = global?.init_expr.get_operators_reader();
        while !operators.eof() {
            if let Operator::RefFunc { .. } = operators.read()? {
                return Err(Refusal::unsupported("a global holds a function reference"));
            }
        }
    }
    Ok(())
}

/// Each body of the code section written again, with its size prefix's length as the linker wrote it.
fn code(payload: &[u8]) -> Result<(Vec<Template>, Vec<usize>), Refusal> {
    let mut at = 0;
    let total = leb::read_index(payload, &mut at)?;
    let mut templates = Vec::new();
    let mut written_bytes = Vec::new();
    for _ in 0..total {
        let start = at;
        let size = leb::read_index(payload, &mut at)? as usize;
        let body = payload.get(at..at + size).ok_or_else(|| Refusal::unsupported("a body runs past its section"))?;
        templates.push(body::function_body(body)?);
        at += size;
        written_bytes.push(at - start);
    }
    if at != payload.len() {
        return Err(Refusal::unsupported("bytes after the code section's bodies"));
    }
    Ok((templates, written_bytes))
}

/// What a module is written from: its sections as read, and the functions it defines with their bodies.
pub(crate) struct Parts<'p, 'a> {
    pub(crate) sections: &'p [Section<'a>],
    pub(crate) imported: usize,
    /// Each defined function's type index.
    pub(crate) types: &'p [u32],
    /// Each defined function's body.
    pub(crate) templates: Vec<&'p Template>,
}

/// For every function, imports first: whether it is kept as itself, and the number it is written with (a function
/// folded into another takes its survivor's).
pub(crate) struct Numbering {
    pub(crate) kept: Vec<bool>,
    pub(crate) renumbered: Vec<u32>,
}

/// How much of a module is written.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Through {
    /// Every section before the code section.
    Header,
    Module,
    /// The whole module, each body with its blocks nothing branches to unwrapped (`blocks.rs`) as it is written.
    Unwrapped,
}

fn kept_types(parts: &Parts<'_, '_>, kept: &[bool]) -> Vec<u8> {
    let types = parts.types.iter().enumerate();
    let types: Vec<u32> = types.filter(|(index, _)| kept[parts.imported + index]).map(|(_, ty)| *ty).collect();
    let mut out = Vec::new();
    leb::write_unsigned(&mut out, types.len() as u64);
    for type_index in types {
        leb::write_unsigned(&mut out, u64::from(type_index));
    }
    out
}

/// The code section of the kept bodies, and how many blocks went: with `through` at [`Through::Unwrapped`] each body
/// with a block nothing branches to is unwrapped as `blocks.rs` would unwrap the written module.
fn kept_code(parts: &Parts<'_, '_>, bodies: &Numbering, through: Through) -> (Vec<u8>, usize) {
    let templates = parts.templates.iter().enumerate();
    let templates: Vec<&Template> =
        templates.filter(|(index, _)| bodies.kept[parts.imported + index]).map(|(_, template)| *template).collect();
    let mut out = Vec::new();
    leb::write_unsigned(&mut out, templates.len() as u64);
    let mut body = Vec::new();
    let mut removed_blocks = 0;
    for template in templates {
        body.clear();
        let unwraps = through == Through::Unwrapped && !template.control.is_empty();
        match unwraps {
            true => removed_blocks += blocks::write_unwrapped(template, &bodies.renumbered, &mut body),
            false => template.write(&bodies.renumbered, &mut body),
        }
        leb::write_sized(&mut out, &body);
    }
    (out, removed_blocks)
}

fn written_custom(payload: &[u8], references: &Numbering) -> Result<Vec<u8>, Refusal> {
    let (name, contents) = sections::custom(payload)?;
    if name != b"name" {
        return Ok(payload.to_vec());
    }
    let mut out = Vec::new();
    leb::write_sized(&mut out, name);
    out.extend(sections::write_names(&sections::names(contents)?, &references.kept, &references.renumbered));
    Ok(out)
}

/// A module written, with what the code section's writing measured.
pub(crate) struct Written {
    pub(crate) module: Vec<u8>,
    /// The code section's payload as read, and as written.
    code_bytes_before: usize,
    code_bytes_after: usize,
    /// How many blocks nothing branches to went ([`Through::Unwrapped`]).
    pub(crate) removed_blocks: usize,
}

/// The module written from `parts`: the function and code sections through `bodies`, a numbering of the functions
/// the parts define, and the sections that name functions (exports, start, elements, `name`) through `references`,
/// a numbering of the functions the sections were read with.
pub(crate) fn emit(
    parts: &Parts<'_, '_>,
    bodies: &Numbering,
    references: &Numbering,
    through: Through,
) -> Result<Written, Refusal> {
    let mut written = Vec::new();
    let mut code_bytes_before = 0;
    let mut code_bytes_after = 0;
    let mut removed_blocks = 0;
    for section in parts.sections {
        let header_ends = through == Through::Header && section.id == sections::CODE;
        if header_ends {
            break;
        }
        let renumbered = &references.renumbered;
        let payload = match section.id {
            sections::FUNCTION => kept_types(parts, &bodies.kept),
            sections::EXPORT => sections::write_exports(&sections::exports(section.payload)?, renumbered),
            sections::START => {
                let mut out = Vec::new();
                leb::write_unsigned(&mut out, u64::from(renumbered[sections::start(section.payload)? as usize]));
                out
            }
            sections::ELEMENT => sections::write_elements(&sections::elements(section.payload)?, renumbered),
            sections::CODE => {
                let code;
                (code, removed_blocks) = kept_code(parts, bodies, through);
                code_bytes_before = section.payload.len();
                code_bytes_after = code.len();
                code
            }
            sections::CUSTOM => {
                if through == Through::Unwrapped {
                    blocks::no_label_names(section.payload)?;
                }
                written_custom(section.payload, references)?
            }
            _ => section.payload.to_vec(),
        };
        written.push((section.id, payload));
    }
    let module = sections::write_module(&written);
    Ok(Written { module, code_bytes_before, code_bytes_after, removed_blocks })
}

#[cfg(test)]
mod tests;
