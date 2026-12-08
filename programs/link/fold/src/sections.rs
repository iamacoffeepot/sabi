//! A module's sections, and the few whose function indices the pass renumbers: read into parts and written back.

use crate::Refusal;
use crate::body;
use crate::leb;

pub const CUSTOM: u8 = 0;
pub const IMPORT: u8 = 2;
pub const FUNCTION: u8 = 3;
pub const GLOBAL: u8 = 6;
pub const EXPORT: u8 = 7;
pub const START: u8 = 8;
pub const ELEMENT: u8 = 9;
pub const CODE: u8 = 10;

/// The sections whose contents name no function: copied as they are. Type, table, memory, data, data count, tag.
pub const COPIED: [u8; 6] = [1, 4, 5, 11, 12, 13];

/// One section as the module holds it.
pub struct Section<'a> {
    pub id: u8,
    pub payload: &'a [u8],
    /// Where the payload starts in the module, for the reader's offsets.
    pub offset: usize,
}

/// Splits a module into its sections.
pub fn sections(module: &[u8]) -> Result<Vec<Section<'_>>, Refusal> {
    const HEADER: [u8; 8] = *b"\0asm\x01\0\0\0";
    if !module.starts_with(&HEADER) {
        return Err(Refusal::unsupported("not a version 1 core module"));
    }

    let mut sections = Vec::new();
    let mut at = HEADER.len();
    while at < module.len() {
        let id = module[at];
        at += 1;
        let size = leb::read_index(module, &mut at)? as usize;
        let payload =
            module.get(at..at + size).ok_or_else(|| Refusal::unsupported("a section runs past the module"))?;
        sections.push(Section { id, payload, offset: at });
        at += size;
    }
    Ok(sections)
}

/// Writes a module from its sections' payloads, each size at its shortest.
pub fn write_module(sections: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut module = b"\0asm\x01\0\0\0".to_vec();
    for (id, payload) in sections {
        module.push(*id);
        leb::write_sized(&mut module, payload);
    }
    module
}

/// A custom section's name and what follows it.
pub fn custom(payload: &[u8]) -> Result<(&[u8], &[u8]), Refusal> {
    let mut at = 0;
    let name = name(payload, &mut at)?;
    Ok((name, &payload[at..]))
}

/// Reads a length-prefixed name and moves `at` past it.
fn name<'a>(bytes: &'a [u8], at: &mut usize) -> Result<&'a [u8], Refusal> {
    let length = leb::read_index(bytes, at)? as usize;
    let name = bytes.get(*at..*at + length).ok_or_else(|| Refusal::unsupported("a name runs past its section"))?;
    *at += length;
    Ok(name)
}

/// Reads how many items follow.
fn count(bytes: &[u8], at: &mut usize) -> Result<u32, Refusal> {
    leb::read_index(bytes, at)
}

/// The function section: each defined function's type index.
pub fn function_types(payload: &[u8]) -> Result<Vec<u32>, Refusal> {
    let mut at = 0;
    let total = count(payload, &mut at)?;
    let types = (0..total).map(|_| leb::read_index(payload, &mut at)).collect::<Result<Vec<_>, _>>()?;
    finished(payload, at, "function")?;
    Ok(types)
}

/// One export.
pub struct Export<'a> {
    pub name: &'a [u8],
    pub kind: u8,
    pub index: u32,
}

impl Export<'_> {
    pub const FUNCTION: u8 = 0;
    pub const TABLE: u8 = 1;
}

/// The export section.
pub fn exports(payload: &[u8]) -> Result<Vec<Export<'_>>, Refusal> {
    const KNOWN_KINDS: std::ops::RangeInclusive<u8> = 0..=4;
    let mut at = 0;
    let total = count(payload, &mut at)?;
    let mut exports = Vec::new();
    for _ in 0..total {
        let name = name(payload, &mut at)?;
        let kind = *payload.get(at).ok_or_else(|| Refusal::unsupported("an export runs past its section"))?;
        at += 1;
        if !KNOWN_KINDS.contains(&kind) {
            return Err(Refusal::unsupported(format!("export kind {kind:#04x}")));
        }
        let index = leb::read_index(payload, &mut at)?;
        exports.push(Export { name, kind, index });
    }
    finished(payload, at, "export")?;
    Ok(exports)
}

pub fn write_exports(exports: &[Export<'_>], renumbered: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    leb::write_unsigned(&mut out, exports.len() as u64);
    for export in exports {
        leb::write_sized(&mut out, export.name);
        out.push(export.kind);
        let index = match export.kind {
            Export::FUNCTION => renumbered[export.index as usize],
            _ => export.index,
        };
        leb::write_unsigned(&mut out, u64::from(index));
    }
    out
}

/// The start section: the start function's index.
pub fn start(payload: &[u8]) -> Result<u32, Refusal> {
    let mut at = 0;
    let function = leb::read_index(payload, &mut at)?;
    finished(payload, at, "start")?;
    Ok(function)
}

/// One element segment that lists function indices: its head (flags, table, offset and kind, written again at
/// shortest length) and the functions.
pub struct Segment {
    pub head: Vec<u8>,
    /// Active: placed in a table at a fixed slot when the module starts (flags 0 and 2).
    pub active: bool,
    pub functions: Vec<u32>,
}

/// The element section. Segments of expressions (flags 4 to 7) are not read: the pass is not run on them.
pub fn elements(payload: &[u8]) -> Result<Vec<Segment>, Refusal> {
    const FUNCTION_KIND: u8 = 0x00;
    let mut at = 0;
    let total = count(payload, &mut at)?;
    let mut segments = Vec::new();
    for _ in 0..total {
        let mut head = Vec::new();
        let flags = leb::read_index(payload, &mut at)?;
        leb::write_unsigned(&mut head, u64::from(flags));
        // Flags 0: active in table 0. 1: passive. 2: active in a table named. 3: declared.
        let table_named = flags == 2;
        let active = flags == 0 || flags == 2;
        let kind_written = flags != 0;
        if flags > 3 {
            return Err(Refusal::unsupported(format!("element segment flags {flags}")));
        }
        if table_named {
            let table = leb::read_index(payload, &mut at)?;
            leb::write_unsigned(&mut head, u64::from(table));
        }
        if active {
            let offset = body::constant_expression(payload, &mut at)?;
            if !offset.cuts.is_empty() {
                return Err(Refusal::unsupported("an element offset names a function"));
            }
            head.extend_from_slice(&offset.bytes);
        }
        if kind_written {
            let kind = *payload.get(at).ok_or_else(|| Refusal::unsupported("an element runs past its section"))?;
            at += 1;
            if kind != FUNCTION_KIND {
                return Err(Refusal::unsupported(format!("element kind {kind:#04x}")));
            }
            head.push(kind);
        }
        let listed = count(payload, &mut at)?;
        let functions = (0..listed).map(|_| leb::read_index(payload, &mut at)).collect::<Result<Vec<_>, _>>()?;
        segments.push(Segment { head, active, functions });
    }
    finished(payload, at, "element")?;
    Ok(segments)
}

pub fn write_elements(segments: &[Segment], renumbered: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    leb::write_unsigned(&mut out, segments.len() as u64);
    for segment in segments {
        out.extend_from_slice(&segment.head);
        leb::write_unsigned(&mut out, segment.functions.len() as u64);
        for function in &segment.functions {
            leb::write_unsigned(&mut out, u64::from(renumbered[*function as usize]));
        }
    }
    out
}

/// One subsection of the `name` section.
pub enum Names<'a> {
    /// Function names (subsection 1): each function's index and its name, length prefix included.
    Functions(Vec<(u32, &'a [u8])>),
    /// Local or label names (subsections 2 and 3): each function's index and its map of names, as written.
    PerFunction(u8, Vec<(u32, &'a [u8])>),
    /// Any other subsection: it names no function.
    Other(u8, &'a [u8]),
}

/// The subsections of a `name` section, from what follows the section's own name.
pub fn names(contents: &[u8]) -> Result<Vec<Names<'_>>, Refusal> {
    const FUNCTIONS: u8 = 1;
    const LOCALS: u8 = 2;
    const LABELS: u8 = 3;
    const LAST_KNOWN: u8 = 11;
    let mut subsections = Vec::new();
    let mut at = 0;
    while at < contents.len() {
        let id = contents[at];
        at += 1;
        let size = leb::read_index(contents, &mut at)? as usize;
        let content = contents
            .get(at..at + size)
            .ok_or_else(|| Refusal::unsupported("a name subsection runs past its section"))?;
        at += size;
        let subsection = match id {
            FUNCTIONS => Names::Functions(name_map(content)?),
            LOCALS | LABELS => Names::PerFunction(id, indirect_name_map(content)?),
            _ if id <= LAST_KNOWN => Names::Other(id, content),
            _ => return Err(Refusal::unsupported(format!("name subsection {id}"))),
        };
        subsections.push(subsection);
    }
    Ok(subsections)
}

/// Writes the `name` section's contents with only the functions kept, renumbered. A function's new number keeps
/// the order of the old ones, so each map stays in increasing index order.
pub fn write_names(subsections: &[Names<'_>], kept: &[bool], renumbered: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    for subsection in subsections {
        let (id, content) = match subsection {
            Names::Functions(entries) => (1, write_entries(entries, kept, renumbered)),
            Names::PerFunction(id, entries) => (*id, write_entries(entries, kept, renumbered)),
            Names::Other(id, content) => (*id, content.to_vec()),
        };
        out.push(id);
        leb::write_sized(&mut out, &content);
    }
    out
}

fn write_entries(entries: &[(u32, &[u8])], kept: &[bool], renumbered: &[u32]) -> Vec<u8> {
    let kept_entries: Vec<_> = entries.iter().filter(|(function, _)| kept[*function as usize]).collect();
    let mut out = Vec::new();
    leb::write_unsigned(&mut out, kept_entries.len() as u64);
    for (function, rest) in kept_entries {
        leb::write_unsigned(&mut out, u64::from(renumbered[*function as usize]));
        out.extend_from_slice(rest);
    }
    out
}

/// A map of names: each index and its name as written (length prefix included).
fn name_map(content: &[u8]) -> Result<Vec<(u32, &[u8])>, Refusal> {
    let mut at = 0;
    let entries = name_map_at(content, &mut at)?;
    finished(content, at, "name map")?;
    Ok(entries)
}

fn name_map_at<'a>(content: &'a [u8], at: &mut usize) -> Result<Vec<(u32, &'a [u8])>, Refusal> {
    let total = count(content, at)?;
    let mut entries = Vec::new();
    for _ in 0..total {
        let index = leb::read_index(content, at)?;
        let start = *at;
        name(content, at)?;
        entries.push((index, &content[start..*at]));
    }
    Ok(entries)
}

/// A map of maps: each function's index and its inner map as written.
fn indirect_name_map(content: &[u8]) -> Result<Vec<(u32, &[u8])>, Refusal> {
    let mut at = 0;
    let total = count(content, &mut at)?;
    let mut entries = Vec::new();
    for _ in 0..total {
        let function = leb::read_index(content, &mut at)?;
        let start = at;
        name_map_at(content, &mut at)?;
        entries.push((function, &content[start..at]));
    }
    finished(content, at, "indirect name map")?;
    Ok(entries)
}

/// Checks a section was read to its end.
fn finished(payload: &[u8], at: usize, what: &str) -> Result<(), Refusal> {
    match at == payload.len() {
        true => Ok(()),
        false => Err(Refusal::unsupported(format!("bytes after the {what} section's items"))),
    }
}
