//! An exact fuel profile by function: the module is rewritten so that each function counts, in three exported
//! globals of its own, the fuel Wasmtime charges for its instructions, how many times it was entered, and how many
//! calls it made to the watched functions (named by the caller of [`instrument`]; none when none is named).
//!
//! A function body is cut into straight runs: a run ends after any instruction that branches, may not fall through
//! or calls out, and a new one starts at every place a branch can land (a loop's start, an arm's start, the point
//! after an `end`). All of a run executes once it starts, so the counter is raised by the run's whole flat cost at
//! its start. A bulk instruction (`memory.copy`, `memory.fill`, `memory.init`, the table forms) also raises it by its
//! count operand, which Wasmtime charges one fuel per unit of. The sum of every function's counter is then the fuel
//! of the run, to the unit; [`crate::measure`] checks that it is.
//!
//! Nothing of the module moves: the counters are globals after every existing one, their exports come after every
//! existing export, and a body that needs a scratch local for a bulk count gets it after its own locals.

mod operator;
mod reader;
#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use reader::{Reader, write_signed, write_unsigned};

/// What every exported fuel counter's name starts with; the rest is the function's index.
pub const FUEL_PREFIX: &str = "cg.fuel.";
/// What every exported entry counter's name starts with; the rest is the function's index.
pub const CALLS_PREFIX: &str = "cg.calls.";
/// What every exported counter of calls to a watched function starts with; the rest is the calling function's index.
pub const SITES_PREFIX: &str = "cg.sites.";
/// The counters each defined function gets, in this order: fuel, entries, calls to a watched function.
const COUNTERS: u32 = 3;
/// The opcodes of `call` and `return_call`, each followed by the callee's index.
const CALL_OPCODES: [u8; 2] = [0x10, 0x12];

/// A module rewritten to count, and the functions it counts.
pub struct Instrumented {
    pub bytes: Vec<u8>,
    pub functions: Vec<Function>,
}

/// A function the module defines.
pub struct Function {
    /// Its index among all functions, imports first.
    pub index: u32,
    /// Its name in the module's name section, as written there; empty when the section names it not.
    pub name: String,
    /// The bytes of its body.
    pub body_bytes: usize,
    /// The instructions of its body, the final `end` included.
    pub operators: usize,
}

/// The fuel Wasmtime charges each time a function is entered, beside its instructions: measured, not read from its
/// source. Over three workloads of two modules the counted instructions fell short of the run's fuel by exactly the
/// number of function entries.
const ENTRY_COST: u64 = 1;

const SECTION_TYPE: u8 = 1;
const SECTION_IMPORT: u8 = 2;
const SECTION_FUNCTION: u8 = 3;
const SECTION_MEMORY: u8 = 5;
const SECTION_GLOBAL: u8 = 6;
const SECTION_EXPORT: u8 = 7;
const SECTION_CODE: u8 = 10;

/// Where a section's id puts it in a module, custom sections aside.
const fn rank(id: u8) -> u8 {
    match id {
        1..=5 => id,
        13 => 6,
        6 => 7,
        7 => 8,
        8 => 9,
        9 => 10,
        12 => 11,
        10 => 12,
        11 => 13,
        _ => 0,
    }
}

struct Section<'bytes> {
    id: u8,
    payload: &'bytes [u8],
}

/// What the rewrite needs to know of the module before it touches the code.
#[derive(Default)]
struct Shape {
    parameter_counts: Vec<u32>,
    imported_functions: u32,
    imported_globals: u32,
    defined_globals: u32,
    function_types: Vec<u32>,
    names: Vec<(u32, String)>,
}

/// Rewrites `bytes` to count fuel and entries by function, and each function's direct calls to the functions the
/// name section names as one of `watched`.
///
/// # Errors
///
/// A module this profiler does not read: a 64-bit memory, a type that is not a plain function type, an instruction
/// of the GC or legacy exception proposals, or bytes that break the binary format. A watched name no function has.
pub fn instrument(bytes: &[u8], watched: &[String]) -> Result<Instrumented, String> {
    let header = bytes.get(..8).ok_or("the module is shorter than its header")?;
    if header != b"\0asm\x01\0\0\0" {
        return Err("the module does not start with the WebAssembly header of version 1".to_owned());
    }
    let sections = sections(&bytes[8..])?;
    let shape = shape(&sections)?;
    let watched = watched_indices(&shape, watched)?;
    let defined = u32::try_from(shape.function_types.len()).map_err(|_| "too many functions")?;
    let first_counter = shape.imported_globals + shape.defined_globals;

    let mut out = bytes[..8].to_vec();
    let mut globals_written = false;
    let mut exports_written = false;
    let mut functions = Vec::new();
    for section in &sections {
        let own_rank = rank(section.id);
        let past_globals = own_rank > rank(SECTION_GLOBAL) && !globals_written;
        if past_globals {
            write_section(&mut out, SECTION_GLOBAL, &globals(&[], 0, defined)?);
            globals_written = true;
        }
        let past_exports = own_rank > rank(SECTION_EXPORT) && !exports_written;
        if past_exports {
            write_section(&mut out, SECTION_EXPORT, &exports(&[], first_counter, &shape)?);
            exports_written = true;
        }
        match section.id {
            SECTION_GLOBAL => {
                write_section(&mut out, SECTION_GLOBAL, &globals(section.payload, shape.defined_globals, defined)?);
                globals_written = true;
            }
            SECTION_EXPORT => {
                write_section(&mut out, SECTION_EXPORT, &exports(section.payload, first_counter, &shape)?);
                exports_written = true;
            }
            SECTION_CODE => {
                let (code, sizes) = code(section.payload, &shape, first_counter, &watched)?;
                write_section(&mut out, SECTION_CODE, &code);
                functions = function_list(&shape, &sizes);
            }
            _ => write_section(&mut out, section.id, section.payload),
        }
    }
    Ok(Instrumented { bytes: out, functions })
}

/// The indices of the functions named as one of `names`; a name no function has is refused.
fn watched_indices(shape: &Shape, names: &[String]) -> Result<BTreeSet<u32>, String> {
    let mut found = BTreeSet::new();
    for name in names {
        let before = found.len();
        found.extend(shape.names.iter().filter(|(_, named)| named == name).map(|(index, _)| *index));
        if found.len() == before {
            return Err(format!("no function in the name section is named {name}"));
        }
    }
    Ok(found)
}

fn function_list(shape: &Shape, sizes: &[BodySize]) -> Vec<Function> {
    let named: BTreeMap<u32, &str> = shape.names.iter().map(|(index, name)| (*index, name.as_str())).collect();
    sizes
        .iter()
        .zip(shape.imported_functions..)
        .map(|((body_bytes, operators), index)| {
            let name = named.get(&index).copied().unwrap_or_default().to_owned();
            Function { index, name, body_bytes: *body_bytes, operators: *operators }
        })
        .collect()
}

fn sections(bytes: &[u8]) -> Result<Vec<Section<'_>>, String> {
    let mut reader = Reader::new(bytes);
    let mut sections = Vec::new();
    while !reader.is_done() {
        let id = reader.byte()?;
        let size = reader.index()?;
        let payload = reader.take(size as usize)?;
        sections.push(Section { id, payload });
    }
    Ok(sections)
}

fn write_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    write_unsigned(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

fn shape(sections: &[Section<'_>]) -> Result<Shape, String> {
    let mut shape = Shape::default();
    for section in sections {
        let mut reader = Reader::new(section.payload);
        match section.id {
            SECTION_TYPE => {
                for _ in 0..reader.index()? {
                    let form = reader.byte()?;
                    if form != 0x60 {
                        return Err(format!("type form 0x{form:02x} is not a plain function type"));
                    }
                    let parameters = reader.index()?;
                    for _ in 0..parameters {
                        operator::value_type(&mut reader)?;
                    }
                    for _ in 0..reader.index()? {
                        operator::value_type(&mut reader)?;
                    }
                    shape.parameter_counts.push(parameters);
                }
            }
            SECTION_IMPORT => imports(&mut reader, &mut shape)?,
            SECTION_FUNCTION => {
                for _ in 0..reader.index()? {
                    shape.function_types.push(reader.index()?);
                }
            }
            SECTION_MEMORY => {
                for _ in 0..reader.index()? {
                    limits(&mut reader)?;
                }
            }
            SECTION_GLOBAL => shape.defined_globals = reader.index()?,
            0 => {
                let name = reader.name()?;
                if name == "name" {
                    shape.names = function_names(&mut reader)?;
                }
            }
            _ => {}
        }
    }
    Ok(shape)
}

fn imports(reader: &mut Reader<'_>, shape: &mut Shape) -> Result<(), String> {
    for _ in 0..reader.index()? {
        reader.name()?;
        reader.name()?;
        match reader.byte()? {
            0 => {
                reader.index()?;
                shape.imported_functions += 1;
            }
            1 => {
                operator::value_type(reader)?;
                limits(reader)?;
            }
            2 => limits(reader)?,
            3 => {
                operator::value_type(reader)?;
                reader.byte()?;
                shape.imported_globals += 1;
            }
            4 => {
                reader.byte()?;
                reader.index()?;
            }
            kind => return Err(format!("import kind {kind} is not one this profiler reads")),
        }
    }
    Ok(())
}

/// Limits of a memory or table; a 64-bit memory is refused, since its bulk counts are not `i32`.
fn limits(reader: &mut Reader<'_>) -> Result<(), String> {
    let flags = reader.byte()?;
    if flags & 0x04 != 0 {
        return Err("the module has a 64-bit memory or table".to_owned());
    }
    reader.unsigned()?;
    if flags & 0x01 != 0 {
        reader.unsigned()?;
    }
    Ok(())
}

fn function_names(reader: &mut Reader<'_>) -> Result<Vec<(u32, String)>, String> {
    while !reader.is_done() {
        let id = reader.byte()?;
        let size = reader.index()?;
        let payload = reader.take(size as usize)?;
        if id != 1 {
            continue;
        }
        let mut names = Reader::new(payload);
        let count = names.index()?;
        let mut found = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let index = names.index()?;
            found.push((index, names.name()?));
        }
        return Ok(found);
    }
    Ok(Vec::new())
}

/// The global section with two zeroed, mutable `i64` counters after the `existing` globals for each function.
fn globals(payload: &[u8], existing: u32, defined: u32) -> Result<Vec<u8>, String> {
    let mut reader = Reader::new(payload);
    if !payload.is_empty() {
        reader.index()?;
    }
    let mut out = Vec::new();
    write_unsigned(&mut out, u64::from(existing) + u64::from(COUNTERS) * u64::from(defined));
    out.extend_from_slice(&payload[reader.at()..]);
    for _ in 0..COUNTERS * defined {
        out.extend_from_slice(&[0x7e, 0x01, 0x42, 0x00, 0x0b]);
    }
    Ok(out)
}

/// The export section with each counter exported after the existing exports.
fn exports(payload: &[u8], first_counter: u32, shape: &Shape) -> Result<Vec<u8>, String> {
    let mut reader = Reader::new(payload);
    let existing = if payload.is_empty() {
        0
    } else {
        reader.index()?
    };
    let defined = shape.function_types.len() as u64;
    let mut out = Vec::new();
    write_unsigned(&mut out, u64::from(existing) + u64::from(COUNTERS) * defined);
    out.extend_from_slice(&payload[reader.at()..]);
    for (offset, index) in (shape.imported_functions..).take(shape.function_types.len()).enumerate() {
        for (slot, prefix) in [FUEL_PREFIX, CALLS_PREFIX, SITES_PREFIX].into_iter().enumerate() {
            let name = format!("{prefix}{index}");
            write_unsigned(&mut out, name.len() as u64);
            out.extend_from_slice(name.as_bytes());
            out.push(0x03);
            write_unsigned(&mut out, u64::from(first_counter) + u64::from(COUNTERS) * offset as u64 + slot as u64);
        }
    }
    Ok(out)
}

/// One original body's size: its bytes and its instructions.
type BodySize = (usize, usize);

/// The code section with every body counting; and each original body's size.
fn code(
    payload: &[u8],
    shape: &Shape,
    first_counter: u32,
    watched: &BTreeSet<u32>,
) -> Result<(Vec<u8>, Vec<BodySize>), String> {
    let mut reader = Reader::new(payload);
    let count = reader.index()?;
    if count as usize != shape.function_types.len() {
        return Err(format!("the code section has {count} bodies for {} functions", shape.function_types.len()));
    }
    let mut out = Vec::new();
    let mut sizes = Vec::with_capacity(count as usize);
    write_unsigned(&mut out, u64::from(count));
    for (offset, type_index) in shape.function_types.iter().enumerate() {
        let size = reader.index()? as usize;
        let body = reader.take(size)?;
        let parameters = *shape
            .parameter_counts
            .get(*type_index as usize)
            .ok_or_else(|| format!("function {offset} has type {type_index}, which the module does not define"))?;
        let counter = first_counter + COUNTERS * u32::try_from(offset).map_err(|_| "too many functions")?;
        let (rewritten, operators) = body_counting(body, parameters, counter, watched)
            .map_err(|error| format!("defined function {offset}: {error}"))?;
        write_unsigned(&mut out, rewritten.len() as u64);
        out.extend_from_slice(&rewritten);
        sizes.push((size, operators));
    }
    Ok((out, sizes))
}

/// One body rewritten, and how many instructions it has: `fuel` is the global of its fuel counter, `fuel + 1` that of
/// its entry counter and `fuel + 2` that of its calls to the `watched` functions.
fn body_counting(body: &[u8], parameters: u32, fuel: u32, watched: &BTreeSet<u32>) -> Result<(Vec<u8>, usize), String> {
    let mut reader = Reader::new(body);
    let entries = reader.index()?;
    let entries_end = reader.at();
    let mut declared = 0u64;
    for _ in 0..entries {
        declared += reader.unsigned()?;
        operator::value_type(&mut reader)?;
    }
    let locals_end = reader.at();
    let scratch = u32::try_from(u64::from(parameters) + declared).map_err(|_| "too many locals")?;

    let mut operators = Vec::new();
    while !reader.is_done() {
        let start = reader.at();
        let operator = operator::read(&mut reader)?;
        operators.push((start, reader.at(), operator));
    }

    let mut run_costs = Vec::new();
    let mut cost = ENTRY_COST;
    for (_, _, operator) in &operators {
        cost += operator.cost;
        if operator.splits {
            run_costs.push(cost);
            cost = 0;
        }
    }
    run_costs.push(cost);

    let needs_scratch = operators.iter().any(|(_, _, operator)| operator.bulk);
    let mut out = Vec::with_capacity(body.len() * 2);
    if needs_scratch {
        write_unsigned(&mut out, u64::from(entries) + 1);
        out.extend_from_slice(&body[entries_end..locals_end]);
        out.extend_from_slice(&[0x01, 0x7f]);
    } else {
        out.extend_from_slice(&body[..locals_end]);
    }

    add_constant(&mut out, fuel + 1, 1);
    let mut runs = run_costs.into_iter();
    let mut run_starts = true;
    for (start, end, operator) in &operators {
        if run_starts {
            let run_cost = runs.next().unwrap_or_default();
            if run_cost > 0 {
                add_constant(&mut out, fuel, run_cost);
            }
        }
        if operator.bulk {
            add_count(&mut out, fuel, scratch);
        }
        if calls_watched(&body[*start..*end], watched)? {
            add_constant(&mut out, fuel + 2, 1);
        }
        out.extend_from_slice(&body[*start..*end]);
        run_starts = operator.splits;
    }
    Ok((out, operators.len()))
}

/// Whether the instruction `bytes` is a direct call of a watched function.
fn calls_watched(bytes: &[u8], watched: &BTreeSet<u32>) -> Result<bool, String> {
    let Some((opcode, rest)) = bytes.split_first() else {
        return Ok(false);
    };
    let is_call = CALL_OPCODES.contains(opcode);
    if !is_call || watched.is_empty() {
        return Ok(false);
    }
    let callee = Reader::new(rest).index()?;
    Ok(watched.contains(&callee))
}

/// `global[counter] += amount`.
fn add_constant(out: &mut Vec<u8>, counter: u32, amount: u64) {
    out.push(0x23);
    write_unsigned(out, u64::from(counter));
    out.push(0x42);
    write_signed(out, i64::try_from(amount).unwrap_or(i64::MAX));
    out.push(0x7c);
    out.push(0x24);
    write_unsigned(out, u64::from(counter));
}

/// `global[counter] += count` for the `i32` count on top of the stack, which stays there.
fn add_count(out: &mut Vec<u8>, counter: u32, scratch: u32) {
    out.push(0x22);
    write_unsigned(out, u64::from(scratch));
    out.push(0x23);
    write_unsigned(out, u64::from(counter));
    out.push(0x20);
    write_unsigned(out, u64::from(scratch));
    out.push(0xad);
    out.push(0x7c);
    out.push(0x24);
    write_unsigned(out, u64::from(counter));
}
