//! Folds identical functions in a linked WASM module and writes every number in its code at its shortest length.
//!
//! The pipeline compiles each `#[inline]` function and generic instance as a copy in every codegen unit that uses
//! it, and the linker keeps every copy; it also patches each relocated index or address in place, at the five bytes
//! the object reserved for it. This pass runs on the linker's output. It folds functions that are the same (equal
//! bodies of the same type, once each direct callee is compared by its class in turn: a fixed-point congruence, as
//! lld's `--icf`), sends their callers to one copy, and writes every body again with its numbers at their shortest.
//!
//! - **No function pointer changes.** A function whose address is taken (in an element segment, by `ref.func`), an
//!   exported function and the start function are never folded and never folded into. Two functions with equal code
//!   may compare unequal as pointers, as they did before.
//! - **No pass over debug information.** Folding and shorter numbers move code, and DWARF records code offsets, so a
//!   module with any `.debug_*` section is handed on as it came.
//! - **The `name` section stays consistent.** Callers of a folded function now call the one kept, the kept function
//!   keeps its name and the folded ones' names go.
//! - **Deterministic.** Each class keeps its lowest-indexed function and the kept functions keep their order, so the
//!   same module always gives the same bytes.
//!
//! Anything the pass does not know how to read (an opcode, a custom section, an element segment of expressions) makes
//! it hand the module on as it came.

mod body;
mod classes;
mod inline;
mod leb;
mod sections;

use body::Reference;
use body::Template;
use classes::Candidate;
use sections::Section;
use std::fmt;
use wasmparser::BinaryReader;
use wasmparser::GlobalSectionReader;
use wasmparser::ImportSectionReader;
use wasmparser::Operator;
use wasmparser::TypeRef;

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
/// the pass does not apply.
#[must_use]
pub fn folded(module: Vec<u8>) -> Vec<u8> {
    let mut current = match fold(&module) {
        Folded::Rewritten { module, .. } => module,
        Folded::Kept(_) => return module,
    };
    if let Ok(Some(inlined)) = inline::optimize(&current) {
        current = match fold(&inlined) {
            Folded::Rewritten { module, .. } => module,
            Folded::Kept(_) => inlined,
        };
    }
    current
}

/// Runs the pass on one module.
#[must_use]
pub fn fold(module: &[u8]) -> Folded {
    match rewrite(module) {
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
    /// Each defined function's body with its size prefix, in bytes, as the linker wrote it.
    pub(crate) written_bytes: Vec<usize>,
    /// For every function, imports first: whether it may never be folded or folded into.
    pub(crate) pinned: Vec<bool>,
}

fn rewrite(module: &[u8]) -> Result<(Vec<u8>, Report), Refusal> {
    let read = read(module)?;

    let candidates: Vec<Candidate<'_>> = (0..read.types.len())
        .map(|index| Candidate {
            type_index: read.types[index],
            template: &read.templates[index],
            pinned: read.pinned[read.imported + index],
        })
        .collect();
    let partition = classes::partition(read.imported, &candidates);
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

    let (rewritten, code_bytes_before, code_bytes_after) = emit_sections_measured(&read, &kept, &renumbered)?;

    let removed: Vec<usize> = (0..survivors.len()).filter(|index| !kept[read.imported + index]).collect();
    let removed_code_bytes: usize = removed.iter().map(|index| read.written_bytes[*index]).sum();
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

pub(crate) fn read(module: &[u8]) -> Result<Read<'_>, Refusal> {
    let sections = sections::sections(module)?;
    let mut imported = 0;
    let mut types = Vec::new();
    let mut templates = Vec::new();
    let mut written_bytes = Vec::new();
    // Every function index outside a call, and every index the `name` section names, to check against the count.
    let mut pins = Vec::new();
    let mut named = Vec::new();
    for section in &sections {
        match section.id {
            sections::CUSTOM => named.extend(custom_section_names(section.payload)?),
            sections::IMPORT => imported = imported_functions(section)?,
            sections::FUNCTION => types = sections::function_types(section.payload)?,
            sections::GLOBAL => no_function_in_globals(section)?,
            sections::EXPORT => pins.extend(
                sections::exports(section.payload)?
                    .iter()
                    .filter(|export| export.kind == sections::Export::FUNCTION)
                    .map(|export| export.index),
            ),
            sections::START => pins.push(sections::start(section.payload)?),
            sections::ELEMENT => {
                pins.extend(sections::elements(section.payload)?.into_iter().flat_map(|segment| segment.functions));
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
    let addresses =
        templates.iter().flat_map(|template| &template.cuts).filter(|cut| cut.reference == Reference::Address);
    pins.extend(addresses.map(|cut| cut.function));
    let callees = templates.iter().flat_map(|template| &template.cuts).map(|cut| cut.function);
    let every_index_in_range = pins.iter().copied().chain(named).chain(callees).all(|index| (index as usize) < total);
    if !every_index_in_range {
        return Err(Refusal::unsupported("a function index past the last function"));
    }

    let mut pinned = vec![false; total];
    for function in pins {
        pinned[function as usize] = true;
    }
    Ok(Read { sections, imported, types, templates, written_bytes, pinned })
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

fn imported_functions(section: &Section<'_>) -> Result<usize, Refusal> {
    let reader = ImportSectionReader::new(BinaryReader::new(section.payload, section.offset as u64))?;
    let mut functions = 0;
    for import in reader.into_imports() {
        let is_function = matches!(import?.ty, TypeRef::Func(_) | TypeRef::FuncExact(_));
        functions += usize::from(is_function);
    }
    Ok(functions)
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

fn kept_types(read: &Read<'_>, kept: &[bool]) -> Vec<u8> {
    let types: Vec<u32> =
        read.types.iter().enumerate().filter(|(index, _)| kept[read.imported + index]).map(|(_, ty)| *ty).collect();
    let mut out = Vec::new();
    leb::write_unsigned(&mut out, types.len() as u64);
    for type_index in types {
        leb::write_unsigned(&mut out, u64::from(type_index));
    }
    out
}

fn kept_code(read: &Read<'_>, kept: &[bool], renumbered: &[u32]) -> Vec<u8> {
    let templates: Vec<&Template> =
        read.templates.iter().enumerate().filter(|(index, _)| kept[read.imported + index]).map(|(_, t)| t).collect();
    let mut out = Vec::new();
    leb::write_unsigned(&mut out, templates.len() as u64);
    let mut body = Vec::new();
    for template in templates {
        body.clear();
        template.write(renumbered, &mut body);
        leb::write_sized(&mut out, &body);
    }
    out
}

fn written_custom(payload: &[u8], kept: &[bool], renumbered: &[u32]) -> Result<Vec<u8>, Refusal> {
    let (name, contents) = sections::custom(payload)?;
    if name != b"name" {
        return Ok(payload.to_vec());
    }
    let mut out = Vec::new();
    leb::write_sized(&mut out, name);
    out.extend(sections::write_names(&sections::names(contents)?, kept, renumbered));
    Ok(out)
}

pub(crate) fn emit_sections(read: &Read<'_>, kept: &[bool], renumbered: &[u32]) -> Result<Vec<u8>, Refusal> {
    let (module, _, _) = emit_sections_measured(read, kept, renumbered)?;
    Ok(module)
}

fn emit_sections_measured(
    read: &Read<'_>,
    kept: &[bool],
    renumbered: &[u32],
) -> Result<(Vec<u8>, usize, usize), Refusal> {
    let mut written = Vec::new();
    let mut code_bytes_before = 0;
    let mut code_bytes_after = 0;
    for section in &read.sections {
        let payload = match section.id {
            sections::FUNCTION => kept_types(read, kept),
            sections::EXPORT => sections::write_exports(&sections::exports(section.payload)?, renumbered),
            sections::START => {
                let mut out = Vec::new();
                leb::write_unsigned(&mut out, u64::from(renumbered[sections::start(section.payload)? as usize]));
                out
            }
            sections::ELEMENT => sections::write_elements(&sections::elements(section.payload)?, renumbered),
            sections::CODE => {
                let code = kept_code(read, kept, renumbered);
                code_bytes_before = section.payload.len();
                code_bytes_after = code.len();
                code
            }
            sections::CUSTOM => written_custom(section.payload, kept, renumbered)?,
            _ => section.payload.to_vec(),
        };
        written.push((section.id, payload));
    }
    Ok((sections::write_module(&written), code_bytes_before, code_bytes_after))
}

#[cfg(test)]
mod tests;
