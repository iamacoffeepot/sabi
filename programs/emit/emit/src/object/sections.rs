//! Reading back the relocatable object the lowering wrote, far enough to add sections to it: its section list, where
//! each function body lies in the code section, and the symbol table of its `linking` section (the tool
//! conventions' `Linking.md`). Every reader answers `None` for bytes that are not laid out as it expects.

use super::leb::{self, Cursor};
use std::collections::BTreeMap;

const CUSTOM: u8 = 0;
pub(super) const IMPORT: u8 = 2;
pub(super) const CODE: u8 = 10;

/// The magic number and version that begin a WASM binary.
const HEADER_BYTES: usize = 8;
/// The subsection of `linking` that holds the symbol table.
const SYMBOL_TABLE: u8 = 8;
const SYMBOL_UNDEFINED: u64 = 0x10;
const SYMBOL_EXPLICIT_NAME: u64 = 0x40;
const SYMBOL_BINDING_LOCAL: u64 = 0x02;
const SYMBOL_KIND_SECTION: u8 = 3;

pub(super) struct Section {
    pub(super) id: u8,
    pub(super) payload: Vec<u8>,
}

impl Section {
    pub(super) fn custom(name: &str, contents: &[u8]) -> Section {
        let mut payload = Vec::with_capacity(name.len() + contents.len() + 5);
        leb::unsigned(&mut payload, name.len() as u64);
        payload.extend_from_slice(name.as_bytes());
        payload.extend_from_slice(contents);
        Section { id: CUSTOM, payload }
    }

    /// The name of a custom section; `None` for any other section.
    pub(super) fn custom_name(&self) -> Option<&str> {
        if self.id != CUSTOM {
            return None;
        }
        Cursor::new(&self.payload).string()
    }
}

/// An object as its header and its sections in order.
pub(super) fn split(object: &[u8]) -> Option<(&[u8], Vec<Section>)> {
    let (header, rest) = object.split_at_checked(HEADER_BYTES)?;
    let mut cursor = Cursor::new(rest);
    let mut sections = Vec::new();
    while !cursor.is_empty() {
        let id = cursor.byte()?;
        let size = cursor.index()? as usize;
        sections.push(Section { id, payload: cursor.take(size)?.to_vec() });
    }
    Some((header, sections))
}

pub(super) fn join(header: &[u8], sections: &[Section]) -> Vec<u8> {
    let mut object = header.to_vec();
    for section in sections {
        object.push(section.id);
        leb::unsigned(&mut object, section.payload.len() as u64);
        object.extend_from_slice(&section.payload);
    }
    object
}

/// Where one function body lies. DWARF in a WASM object gives a code address as an offset into the code section's
/// payload, and a function's address is that of its body, after the body's own size field.
#[derive(Clone, Copy)]
pub(super) struct Body {
    pub(super) offset_bytes: u32,
    pub(super) size_bytes: u32,
}

/// The bodies of a code section, in function-index order of the functions the object defines.
pub(super) fn bodies(code_payload: &[u8]) -> Option<Vec<Body>> {
    let mut cursor = Cursor::new(code_payload);
    let count = cursor.index()?;
    let mut bodies = Vec::new();
    for _ in 0..count {
        let size_bytes = cursor.index()?;
        let offset_bytes = u32::try_from(code_payload.len() - cursor.remaining().len()).ok()?;
        cursor.take(size_bytes as usize)?;
        bodies.push(Body { offset_bytes, size_bytes });
    }
    Some(bodies)
}

/// How many functions an import section imports. They take the first function indexes, before the defined ones.
pub(super) fn imported_functions(import_payload: &[u8]) -> Option<u32> {
    let mut cursor = Cursor::new(import_payload);
    let count = cursor.index()?;
    let mut functions = 0;
    for _ in 0..count {
        cursor.string()?;
        cursor.string()?;
        match cursor.byte()? {
            0 => {
                cursor.index()?;
                functions += 1;
            }
            1 => {
                cursor.byte()?;
                limits(&mut cursor)?;
            }
            2 => limits(&mut cursor)?,
            3 => {
                cursor.take(2)?;
            }
            4 => {
                cursor.byte()?;
                cursor.index()?;
            }
            _ => return None,
        }
    }
    Some(functions)
}

fn limits(cursor: &mut Cursor<'_>) -> Option<()> {
    let flags = cursor.byte()?;
    cursor.unsigned()?;
    let has_maximum = flags & 1 != 0;
    if has_maximum {
        cursor.unsigned()?;
    }
    Some(())
}

pub(super) struct SymbolTable {
    /// How many symbols the table holds; a symbol added after them gets this index.
    pub(super) count: u32,
    /// Each function the object defines, by its linking name: its index in the symbol table and its function index.
    pub(super) defined_functions: BTreeMap<String, (u32, u32)>,
    /// Each function symbol that carries a name, defined or imported, by that name: its index in the symbol table.
    pub(super) functions: BTreeMap<String, u32>,
}

/// The symbol table of a `linking` section's payload.
pub(super) fn symbol_table(linking_payload: &[u8]) -> Option<SymbolTable> {
    let table = subsections(linking_payload)?.into_iter().find(|(kind, _)| *kind == SYMBOL_TABLE)?.1;
    let mut cursor = Cursor::new(table);
    let count = cursor.index()?;
    let mut defined_functions = BTreeMap::new();
    let mut functions = BTreeMap::new();
    for index in 0..count {
        let kind = cursor.byte()?;
        let flags = cursor.unsigned()?;
        let defined = flags & SYMBOL_UNDEFINED == 0;
        match kind {
            0 | 2 | 4 | 5 => {
                let element = cursor.index()?;
                let named = defined || flags & SYMBOL_EXPLICIT_NAME != 0;
                if !named {
                    continue;
                }
                let name = cursor.string()?;
                if kind == 0 {
                    functions.insert(name.to_owned(), index);
                }
                let defined_function = kind == 0 && defined;
                if defined_function {
                    defined_functions.insert(name.to_owned(), (index, element));
                }
            }
            1 => {
                cursor.string()?;
                if defined {
                    cursor.index()?;
                    cursor.unsigned()?;
                    cursor.unsigned()?;
                }
            }
            // A section symbol names a section by its index, which adding sections would move.
            _ => return None,
        }
    }
    Some(SymbolTable { count, defined_functions, functions })
}

/// The `linking` payload with one local section symbol appended for each section index given. The new symbols take
/// the indexes after the existing ones, in the order given.
pub(super) fn with_section_symbols(linking_payload: &[u8], section_indexes: &[u32]) -> Option<Vec<u8>> {
    let mut cursor = Cursor::new(linking_payload);
    let name = cursor.string()?;
    let version = cursor.unsigned()?;
    let mut payload = Vec::with_capacity(linking_payload.len() + 16);
    leb::unsigned(&mut payload, name.len() as u64);
    payload.extend_from_slice(name.as_bytes());
    leb::unsigned(&mut payload, version);

    for (kind, data) in subsections(linking_payload)? {
        let mut rewritten = Vec::new();
        if kind == SYMBOL_TABLE {
            let mut table = Cursor::new(data);
            let count = table.unsigned()?;
            leb::unsigned(&mut rewritten, count + section_indexes.len() as u64);
            rewritten.extend_from_slice(table.remaining());
            for &section in section_indexes {
                rewritten.push(SYMBOL_KIND_SECTION);
                leb::unsigned(&mut rewritten, SYMBOL_BINDING_LOCAL);
                leb::unsigned(&mut rewritten, u64::from(section));
            }
        } else {
            rewritten.extend_from_slice(data);
        }
        payload.push(kind);
        leb::unsigned(&mut payload, rewritten.len() as u64);
        payload.extend_from_slice(&rewritten);
    }
    Some(payload)
}

/// The `linking` payload with one more subsection, of a kind it does not hold yet, placed right after the symbol
/// table: a subsection that names symbols by index can be read only once the table has been. `None` when the
/// payload has no symbol table or already holds that kind.
pub(super) fn with_subsection_after_symbol_table(linking_payload: &[u8], kind: u8, contents: &[u8]) -> Option<Vec<u8>> {
    let found = subsections(linking_payload)?;
    let has_kind = found.iter().any(|(existing, _)| *existing == kind);
    let has_table = found.iter().any(|(existing, _)| *existing == SYMBOL_TABLE);
    if has_kind || !has_table {
        return None;
    }
    let mut cursor = Cursor::new(linking_payload);
    let name = cursor.string()?;
    let version = cursor.unsigned()?;
    let mut payload = Vec::with_capacity(linking_payload.len() + contents.len() + 6);
    leb::unsigned(&mut payload, name.len() as u64);
    payload.extend_from_slice(name.as_bytes());
    leb::unsigned(&mut payload, version);
    for (existing, data) in found {
        payload.push(existing);
        leb::unsigned(&mut payload, data.len() as u64);
        payload.extend_from_slice(data);
        if existing == SYMBOL_TABLE {
            payload.push(kind);
            leb::unsigned(&mut payload, contents.len() as u64);
            payload.extend_from_slice(contents);
        }
    }
    Some(payload)
}

/// The subsections of a `linking` payload: each one's kind and bytes, in order.
fn subsections(linking_payload: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let mut cursor = Cursor::new(linking_payload);
    cursor.string()?;
    cursor.unsigned()?;
    let mut found = Vec::new();
    while !cursor.is_empty() {
        let kind = cursor.byte()?;
        let size = cursor.index()? as usize;
        found.push((kind, cursor.take(size)?));
    }
    Some(found)
}
