//! Calls through the table made direct (`link.direct_calls`), before step 11's first round: a `call_indirect`
//! whose slot is a constant becomes a `call` of the function an element segment puts in that slot, when that
//! function has the type the call names. Step 11 can then take the callee as it takes any other.
//!
//! A slot is a constant when it is written as `i32.const slot`, or read from read-only data as `i32.const address;
//! i32.load offset` (a vtable's slot: `lowering`'s constant loads leave it a load, since the linker writes it).
//!
//! A slot is trusted only when nothing can change the table or the word it is read from:
//!
//! - the module has one table, neither imported nor exported, so only the module's own code could change it, and no
//!   body has `table.set`, `table.grow`, `table.copy`, `table.init` or `table.fill`;
//! - every element segment that is active fills table 0 from a constant offset, so the slots are known when the
//!   module starts and stay as they are;
//! - a loaded slot is a word of the data segment the `name` section calls `.rodata`, which no other active segment
//!   overlaps: the program never writes its read-only data, the same trust `lowering`'s constant loads place in it.
//!
//! The call keeps its arguments; only the instructions that make the slot and the `call_indirect` go. Dropping the
//! load drops no trap: the word lies inside a segment, so inside the memory.

use crate::Read;
use crate::Refusal;
use crate::body::{self, Cut, IndirectSite, Reference, Slot, Template};
use crate::sections;
use std::collections::BTreeMap;
use wasmparser::{
    BinaryReader, CompositeInnerType, DataKind, DataSectionReader, ElementItems, ElementKind, ElementSectionReader,
    FuncType, ImportSectionReader, KnownCustom, Name, Operator, TableSectionReader, TypeRef, TypeSectionReader,
};

const TYPE: u8 = 1;
const TABLE: u8 = 4;
const DATA: u8 = 11;
const CALL: u8 = 0x10;

/// Each body with a call through a constant slot made direct, by its index among the defined functions. None when
/// no slot can be trusted.
pub(crate) fn direct_calls(read: &Read<'_>) -> Result<Vec<(usize, Template)>, Refusal> {
    let any_site = read.templates.iter().any(|template| !template.indirect.is_empty());
    let table_written = read.templates.iter().any(|template| template.writes_table);
    if !any_site || table_written {
        return Ok(Vec::new());
    }
    let Some(known) = Known::read(read)? else {
        return Ok(Vec::new());
    };

    let total = read.imported + read.types.len();
    let same_numbers: Vec<u32> = (0..total as u32).collect();
    let mut rewritten = Vec::new();
    for (index, template) in read.templates.iter().enumerate() {
        let direct: Vec<(IndirectSite, u32)> =
            template.indirect.iter().filter_map(|site| known.callee(read, site).map(|callee| (*site, callee))).collect();
        if direct.is_empty() {
            continue;
        }
        // Walked again, so the body's sites, cuts and the reader's agreement are those of the bytes as written.
        let mut written = Vec::new();
        with_calls(template, &direct).write(&same_numbers, &mut written);
        rewritten.push((index, body::function_body(&written)?));
    }
    Ok(rewritten)
}

/// The template with each site's instructions written as a `call` of its callee.
fn with_calls(template: &Template, direct: &[(IndirectSite, u32)]) -> Template {
    let mut bytes = Vec::with_capacity(template.bytes.len());
    let mut cuts = Vec::with_capacity(template.cuts.len() + direct.len());
    let mut cuts_left = template.cuts.iter().peekable();
    let mut from = 0;
    for (site, callee) in direct {
        // A cut at the site's first byte is the index of the instruction before it.
        while let Some(cut) = cuts_left.next_if(|cut| cut.at <= site.from) {
            cuts.push(Cut { at: bytes.len() + cut.at - from, function: cut.function, reference: cut.reference });
        }
        bytes.extend_from_slice(&template.bytes[from..site.from]);
        bytes.push(CALL);
        cuts.push(Cut { at: bytes.len(), function: *callee, reference: Reference::Call });
        from = site.to;
    }
    for cut in cuts_left {
        cuts.push(Cut { at: bytes.len() + cut.at - from, function: cut.function, reference: cut.reference });
    }
    bytes.extend_from_slice(&template.bytes[from..]);
    Template { bytes, cuts, indirect: Vec::new(), writes_table: false, control: Vec::new() }
}

/// What the module's sections say of its table and its read-only data.
struct Known {
    /// Each type, a function type that is final and has no supertype, or none.
    types: Vec<Option<FuncType>>,
    /// Each slot of table 0 an active segment fills, and its function.
    slots: BTreeMap<u32, u32>,
    /// Where `.rodata` starts in memory, and its bytes; empty when the module names none.
    read_only_at: u32,
    read_only: Vec<u8>,
}

impl Known {
    /// The facts, or none when the table could change.
    fn read(read: &Read<'_>) -> Result<Option<Self>, Refusal> {
        let mut types = Vec::new();
        let mut tables = 0;
        let mut table_shared = false;
        let mut slots = BTreeMap::new();
        let mut slots_unknown = false;
        let mut segments = Vec::new();
        let mut data_names = BTreeMap::new();
        for section in &read.sections {
            let reader = BinaryReader::new(section.payload, section.offset as u64);
            match section.id {
                TYPE => {
                    for group in TypeSectionReader::new(reader)? {
                        for sub in group?.into_types() {
                            let plain = sub.is_final && sub.supertype_idxs.is_empty();
                            let function = match sub.composite_type.inner {
                                CompositeInnerType::Func(function) if plain => Some(function),
                                _ => None,
                            };
                            types.push(function);
                        }
                    }
                }
                sections::IMPORT => {
                    for import in ImportSectionReader::new(reader)?.into_imports() {
                        table_shared |= matches!(import?.ty, TypeRef::Table(_));
                    }
                }
                TABLE => tables += TableSectionReader::new(reader)?.count(),
                sections::EXPORT => {
                    let exports = sections::exports(section.payload)?;
                    table_shared |= exports.iter().any(|export| export.kind == sections::Export::TABLE);
                }
                sections::ELEMENT => {
                    for segment in ElementSectionReader::new(reader)? {
                        let segment = segment?;
                        let ElementKind::Active { table_index, offset_expr } = segment.kind else {
                            continue;
                        };
                        let offset = constant(&offset_expr);
                        let (ElementItems::Functions(functions), 0, Some(offset)) =
                            (segment.items, table_index.unwrap_or(0), offset)
                        else {
                            slots_unknown = true;
                            continue;
                        };
                        for (place, function) in functions.into_iter().enumerate() {
                            slots.insert(offset + place as u32, function?);
                        }
                    }
                }
                DATA => {
                    for (number, segment) in DataSectionReader::new(reader)?.into_iter().enumerate() {
                        let segment = segment?;
                        let DataKind::Active { memory_index: 0, offset_expr } = segment.kind else {
                            continue;
                        };
                        let at = constant(&offset_expr);
                        segments.push(DataSegment { number: number as u32, at, bytes: segment.data.to_vec() });
                    }
                }
                sections::CUSTOM => data_names.extend(data_segment_names(section)?),
                _ => {}
            }
        }
        let one_table = tables == 1;
        if !one_table || table_shared || slots_unknown {
            return Ok(None);
        }

        let read_only_number = data_names.iter().find(|(_, name)| name.as_str() == ".rodata").map(|(number, _)| *number);
        let read_only = segments.iter().find(|segment| Some(segment.number) == read_only_number);
        let (read_only_at, read_only) = match read_only {
            Some(segment @ DataSegment { at: Some(at), bytes, .. }) if !overlapped(segment, &segments) => {
                (*at, bytes.clone())
            }
            _ => (0, Vec::new()),
        };
        Ok(Some(Known { types, slots, read_only_at, read_only }))
    }

    /// The function a site calls, when its slot is trusted and the function has the call's type.
    fn callee(&self, read: &Read<'_>, site: &IndirectSite) -> Option<u32> {
        let slot = match site.slot {
            Slot::Constant(slot) => slot,
            Slot::Loaded(address) => self.read_only_word(address)?,
        };
        let callee = *self.slots.get(&slot)?;
        let defined = (callee as usize).checked_sub(read.imported)?;
        let callee_type = self.types.get(*read.types.get(defined)? as usize)?.as_ref()?;
        let call_type = self.types.get(site.type_index as usize)?.as_ref()?;
        let same_type = callee_type == call_type;
        same_type.then_some(callee)
    }

    /// The little-endian word of `.rodata` at `address`, when all four bytes lie inside it.
    fn read_only_word(&self, address: u32) -> Option<u32> {
        let start = address.checked_sub(self.read_only_at)? as usize;
        let word = self.read_only.get(start..start + 4)?;
        Some(u32::from_le_bytes(word.try_into().ok()?))
    }
}

/// An active data segment of memory 0.
struct DataSegment {
    number: u32,
    /// Where it starts in memory: none when its offset is not a constant.
    at: Option<u32>,
    bytes: Vec<u8>,
}

impl DataSegment {
    /// Where it lies in memory, end excluded, when its offset is a constant.
    fn span(&self) -> Option<(u64, u64)> {
        let at = u64::from(self.at?);
        Some((at, at + self.bytes.len() as u64))
    }
}

/// Whether another active segment may write over `segment` when the module starts (one whose place is not known
/// counts).
fn overlapped(segment: &DataSegment, segments: &[DataSegment]) -> bool {
    let Some((start, end)) = segment.span() else {
        return true;
    };
    let others = segments.iter().filter(|other| other.number != segment.number);
    others.map(DataSegment::span).any(|span| match span {
        Some((other_start, other_end)) => other_start < end && start < other_end,
        None => true,
    })
}

/// An `i32.const` offset's value.
fn constant(expression: &wasmparser::ConstExpr<'_>) -> Option<u32> {
    let mut operators = expression.get_operators_reader();
    match operators.read() {
        Ok(Operator::I32Const { value }) => Some(value as u32),
        _ => None,
    }
}

/// The data segments the `name` section names, by number.
fn data_segment_names(section: &sections::Section<'_>) -> Result<Vec<(u32, String)>, Refusal> {
    let reader = BinaryReader::new(section.payload, section.offset as u64);
    let custom = wasmparser::CustomSectionReader::new(reader)?;
    let mut names = Vec::new();
    if let KnownCustom::Name(subsections) = custom.as_known() {
        for subsection in subsections {
            if let Name::Data(map) = subsection? {
                for naming in map {
                    let naming = naming?;
                    names.push((naming.index, naming.name.to_string()));
                }
            }
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::leb;

    fn sized(content: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        leb::write_sized(&mut out, content);
        out
    }

    /// Function 0 calls slot 1 twice through the table: once as `i32.const 1`, once as the word `.rodata` holds at
    /// address 16, with `call_type` as the call's type. An element segment puts function 1, of type 0, in slot 1.
    fn module(call_type: u8, exports: &[u8], function_one: &[u8]) -> Vec<u8> {
        let caller = sized(&[0x00, 0x41, 0x01, 0x11, call_type, 0x00, 0x41, 0x10, 0x28, 0x02, 0x00, 0x11, call_type, 0x00, 0x0b]);
        let names = [sized(b"name"), vec![0x09], sized(&[0x01, 0x00, 0x07, b'.', b'r', b'o', b'd', b'a', b't', b'a'])];
        let parts = [
            (1, vec![0x02, 0x60, 0x00, 0x00, 0x60, 0x00, 0x01, 0x7f]),
            (3, vec![0x02, 0x00, 0x00]),
            (4, vec![0x01, 0x70, 0x00, 0x02]),
            (5, vec![0x01, 0x00, 0x01]),
            (7, exports.to_vec()),
            (9, vec![0x01, 0x00, 0x41, 0x01, 0x0b, 0x01, 0x01]),
            (10, [vec![0x02], caller, sized(function_one)].concat()),
            (11, vec![0x01, 0x00, 0x41, 0x10, 0x0b, 0x04, 0x01, 0x00, 0x00, 0x00]),
            (0, names.concat()),
        ];
        sections::write_module(&parts)
    }

    const NO_EXPORTS: [u8; 1] = [0x00];
    const NOTHING: [u8; 2] = [0x00, 0x0b];

    #[test]
    fn a_constant_slot_and_a_slot_read_from_read_only_data_become_direct_calls() {
        let bytes = module(0x00, &NO_EXPORTS, &NOTHING);
        let read = crate::read(&bytes).unwrap();
        let rewritten = direct_calls(&read).unwrap();

        let [(0, template)] = rewritten.as_slice() else { panic!("function 0 alone is rewritten") };
        assert_eq!(template.bytes, [0x00, 0x10, 0x10, 0x0b]);
        let callees: Vec<(usize, u32)> = template.cuts.iter().map(|cut| (cut.at, cut.function)).collect();
        assert_eq!(callees, [(2, 1), (3, 1)]);
    }

    // The unsound neighbours: a call of another type than the slot's function traps, so it stays; a table the
    // host can see (exported) or the module can write (`table.set` in a body) may hold another function by the time
    // the call runs.
    #[test]
    fn a_slot_of_another_type_or_a_table_that_can_change_keeps_the_call_indirect() {
        let other_type = module(0x01, &NO_EXPORTS, &NOTHING);
        let exported = module(0x00, &[0x01, 0x01, b't', 0x01, 0x00], &NOTHING);
        let table_set = module(0x00, &NO_EXPORTS, &[0x00, 0x41, 0x00, 0xd0, 0x70, 0x26, 0x00, 0x0b]);
        for bytes in [other_type, exported, table_set] {
            let read = crate::read(&bytes).unwrap();
            assert!(direct_calls(&read).unwrap().is_empty());
        }
    }
}
