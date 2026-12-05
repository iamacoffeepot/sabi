//! Line-level debug information: for a unit compiled with debug information, each function that states where it
//! is defined gets a DWARF entry with its name, address range, file and line, and a line-table row for its start
//! and for each run of code the lowering reports as lowered from an instruction with a source location. A trap's
//! backtrace then names, for every frame, the file and line of the instruction that trapped or called.
//!
//! Code before the first such run (the prologue) and code from an instruction without a location stand under the
//! row before them, which at the start of a function is the function's own place.
//!
//! The lowering writes no debug information, so this is our own code on top of it: the finished object is read
//! back for where each function body lies and for its symbol table, and the `.debug_*` sections with their
//! `reloc..debug_*` sections are added in the places the tool conventions' `Linking.md` and LLVM's objects put them.
//!
//! Not written: types, variables, parameters, inlined calls, lexical scopes, call frame information, and anything
//! for a function without a location. A unit without a `DebugUnit` gets nothing, as the contract says.

mod dwarf;

use super::EmitError;
use super::function::Run;
use super::leb;
use super::sections::{self, Body, Section};
use crate::unit_ir::UnitIr;
use dwarf::{Contents, Target};

/// The relocation types of `Linking.md` for four bytes that hold a function's address plus an addend, and the
/// offset of a section plus an addend.
const R_WASM_FUNCTION_OFFSET_I32: u8 = 8;
const R_WASM_SECTION_OFFSET_I32: u8 = 9;

/// One function as the debug sections describe it.
struct Described<'unit> {
    /// The linking name, which is the only name the unit has for it.
    name: &'unit str,
    /// Its index in the object's symbol table.
    symbol: u32,
    body: Body,
    /// Index into the files the line table lists.
    file: u32,
    line: u32,
    column: u32,
    /// The line-table rows after the one at the function's start, in ascending offset order.
    rows: Vec<Row>,
}

/// From this offset in the function on, the code is from this place.
struct Row {
    offset_bytes: u32,
    file: u32,
    line: u32,
    column: u32,
}

/// The file, line and column of one entry of the unit's location table.
fn place(unit: &UnitIr, location: u32) -> Option<(&str, u32, u32)> {
    let location = unit.source_locations.get(location as usize)?;
    let path = unit.source_files.get(location.file as usize)?;
    Some((path.as_str(), location.line, location.column))
}

/// The index of a path among the files the line table lists, added when it is not there yet.
fn listed<'unit>(files: &mut Vec<&'unit str>, path: &'unit str) -> u32 {
    let position = match files.iter().position(|file| *file == path) {
        Some(position) => position,
        None => {
            files.push(path);
            files.len() - 1
        }
    };
    position as u32
}

/// The object with debug sections added, when the unit asks for them and has anything to describe.
///
/// `runs` holds, for each function of the unit in the unit's order, where its instructions' code landed.
pub(super) fn add(object: Vec<u8>, unit: &UnitIr, runs: &[Vec<Run>]) -> Result<Vec<u8>, EmitError> {
    let Some(debug) = &unit.debug else {
        return Ok(object);
    };
    let unreadable = |what: &str| EmitError::DebugInformation { reason: format!("the lowering's object has no readable {what}") };
    let (header, mut sections) = sections::split(&object).ok_or_else(|| unreadable("section list"))?;

    let linking = sections.iter().position(|section| section.custom_name() == Some("linking")).ok_or_else(|| unreadable("`linking` section"))?;
    let symbols = sections::symbol_table(&sections[linking].payload).ok_or_else(|| unreadable("symbol table"))?;
    let imported = match sections.iter().find(|section| section.id == sections::IMPORT) {
        Some(section) => sections::imported_functions(&section.payload).ok_or_else(|| unreadable("import section"))?,
        None => 0,
    };
    let bodies = match sections.iter().find(|section| section.id == sections::CODE) {
        Some(section) => sections::bodies(&section.payload).ok_or_else(|| unreadable("code section"))?,
        None => Vec::new(),
    };

    let mut files: Vec<&str> = Vec::new();
    let mut described = Vec::new();
    for (function, runs) in unit.functions.iter().zip(runs) {
        let Some(location) = function.location else {
            continue;
        };
        let name = unit.symbols.get(function.symbol as usize).map(|symbol| symbol.name.as_str()).unwrap_or_default();
        let missing = |what: &str| EmitError::DebugInformation { reason: format!("`{name}` has no {what}") };
        let (path, line, column) = place(unit, location).ok_or_else(|| missing("such source location or file in the unit"))?;
        let &(symbol, index) = symbols.defined_functions.get(name).ok_or_else(|| missing("symbol in the object"))?;
        let body = index.checked_sub(imported).and_then(|defined| bodies.get(defined as usize)).ok_or_else(|| missing("body in the object"))?;
        let file = listed(&mut files, path);

        let mut rows = Vec::new();
        for run in runs {
            // An instruction without a location stays under the row before it.
            let Some(location) = run.location else {
                continue;
            };
            let inside = run.offset_bytes < body.size_bytes;
            if !inside {
                return Err(missing("code where the lowering reports an instruction"));
            }
            let (path, line, column) = place(unit, location).ok_or_else(|| missing("such source location or file in the unit, which an instruction names"))?;
            rows.push(Row { offset_bytes: run.offset_bytes, file: listed(&mut files, path), line, column });
        }
        described.push(Described { name, symbol, body: *body, file, line, column, rows });
    }
    if described.is_empty() {
        return Ok(object);
    }

    // The debug sections go just before `linking`, as LLVM places them, so no section already written changes its
    // index except `linking` and those after it, which nothing refers to by index.
    let written = dwarf::write(&unit.name, debug, &files, &described);
    let first = linking as u32;
    let placed = [
        (".debug_abbrev", Contents { bytes: written.abbreviations, relocations: Vec::new() }),
        (".debug_info", written.information),
        (".debug_ranges", written.ranges),
        (".debug_line", written.lines),
    ];
    // The sections that others point into, as `dwarf::Section` orders them, each with a symbol after the existing ones.
    let pointed_into = [first, first + 2, first + 3];
    let section_symbol = |section: dwarf::Section| symbols.count + section as u32;

    let mut relocation_sections = Vec::new();
    for (position, (name, contents)) in placed.iter().enumerate() {
        if contents.relocations.is_empty() {
            continue;
        }
        let mut entries = Vec::new();
        leb::unsigned(&mut entries, u64::from(first) + position as u64);
        leb::unsigned(&mut entries, contents.relocations.len() as u64);
        for relocation in &contents.relocations {
            let (kind, symbol) = match relocation.target {
                Target::Function { symbol } => (R_WASM_FUNCTION_OFFSET_I32, symbol),
                Target::Section(section) => (R_WASM_SECTION_OFFSET_I32, section_symbol(section)),
            };
            entries.push(kind);
            leb::unsigned(&mut entries, u64::from(relocation.offset_bytes));
            leb::unsigned(&mut entries, u64::from(symbol));
            leb::signed(&mut entries, i64::from(relocation.addend));
        }
        relocation_sections.push(Section::custom(&format!("reloc.{name}"), &entries));
    }

    sections[linking].payload = sections::with_section_symbols(&sections[linking].payload, &pointed_into).ok_or_else(|| unreadable("symbol table"))?;
    // Relocation sections follow the ones the lowering wrote, which follow `linking`.
    let is_relocations = |section: &Section| section.custom_name().is_some_and(|name| name.starts_with("reloc."));
    let after = sections.iter().rposition(is_relocations).unwrap_or(linking) + 1;
    drop(sections.splice(after..after, relocation_sections));
    let debug_sections = placed.iter().map(|(name, contents)| Section::custom(name, &contents.bytes));
    drop(sections.splice(linking..linking, debug_sections));
    Ok(sections::join(header, &sections))
}
