//! A DWARF version 4 writer for exactly what function-level line information needs, and nothing else: one
//! compilation unit, one `DW_TAG_subprogram` per function, an address range per function, and a line table with one
//! row per function. Written from the DWARF 4 standard (sections 3.1, 3.3, 6.2 and 7.5 to 7.7); the form and
//! attribute numbers below are the standard's.
//!
//! Strings are written in place (`DW_FORM_string`), so there is no `.debug_str` and no relocation into one. Every
//! code address is a relocation against the function's symbol, because the linker moves and drops functions; every
//! reference from one debug section into another is a relocation against that section, because the linker joins
//! the same section of every object.

use super::Described;
use crate::object::leb;
use crate::unit_ir::DebugUnit;

const VERSION: u16 = 4;
const ADDRESS_BYTES: u8 = 4;
const DW_LANG_RUST: u16 = 0x1c;

const DW_TAG_COMPILE_UNIT: u64 = 0x11;
const DW_TAG_SUBPROGRAM: u64 = 0x2e;
const DW_AT_NAME: u64 = 0x03;
const DW_AT_STMT_LIST: u64 = 0x10;
const DW_AT_LOW_PC: u64 = 0x11;
const DW_AT_HIGH_PC: u64 = 0x12;
const DW_AT_LANGUAGE: u64 = 0x13;
const DW_AT_COMP_DIR: u64 = 0x1b;
const DW_AT_PRODUCER: u64 = 0x25;
const DW_AT_DECL_FILE: u64 = 0x3a;
const DW_AT_DECL_LINE: u64 = 0x3b;
const DW_AT_RANGES: u64 = 0x55;
const DW_AT_LINKAGE_NAME: u64 = 0x6e;
const DW_FORM_ADDR: u64 = 0x01;
const DW_FORM_DATA2: u64 = 0x05;
const DW_FORM_DATA4: u64 = 0x06;
const DW_FORM_STRING: u64 = 0x08;
const DW_FORM_UDATA: u64 = 0x0f;
const DW_FORM_SEC_OFFSET: u64 = 0x17;

const UNIT_ABBREVIATION: u64 = 1;
const FUNCTION_ABBREVIATION: u64 = 2;

const DW_LNS_COPY: u8 = 1;
const DW_LNS_ADVANCE_PC: u8 = 2;
const DW_LNS_ADVANCE_LINE: u8 = 3;
const DW_LNS_SET_FILE: u8 = 4;
const DW_LNS_SET_COLUMN: u8 = 5;
const DW_LNE_END_SEQUENCE: u8 = 1;
const DW_LNE_SET_ADDRESS: u8 = 2;
/// How many operands each standard opcode 1 to 12 takes; a reader skips opcodes it does not know by this table.
const STANDARD_OPCODE_OPERANDS: [u8; 12] = [0, 1, 1, 1, 1, 0, 0, 0, 1, 0, 0, 1];

/// The debug sections that others point into.
#[derive(Clone, Copy)]
pub(super) enum Section {
    Abbreviations,
    Ranges,
    Lines,
}

pub(super) enum Target {
    /// The address of the function with this index in the object's symbol table.
    Function { symbol: u32 },
    /// The start of this object's part of a debug section.
    Section(Section),
}

/// Four bytes that the linker must fill in: the target's final place plus the addend.
pub(super) struct Relocation {
    pub(super) offset_bytes: u32,
    pub(super) target: Target,
    pub(super) addend: i32,
}

/// One section's contents and the relocations inside it.
#[derive(Default)]
pub(super) struct Contents {
    pub(super) bytes: Vec<u8>,
    pub(super) relocations: Vec<Relocation>,
}

impl Contents {
    fn u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn unsigned(&mut self, value: u64) {
        leb::unsigned(&mut self.bytes, value);
    }

    fn string(&mut self, text: &str) {
        // A string ends at its first zero byte, so one inside the text would cut it short.
        self.bytes.extend(text.bytes().filter(|&byte| byte != 0));
        self.bytes.push(0);
    }

    /// A code address inside a function. Until the linker fills it in it holds the address in this object.
    fn address(&mut self, function: &Described<'_>, offset_bytes: u32) {
        let relocation = Relocation {
            offset_bytes: self.bytes.len() as u32,
            target: Target::Function { symbol: function.symbol },
            addend: offset_bytes as i32,
        };
        self.relocations.push(relocation);
        self.u32(function.body.offset_bytes + offset_bytes);
    }

    /// One row of a line-table sequence: moves the state machine from the row before, `at`, and emits the row.
    fn row(&mut self, at: &mut Place, offset_bytes: u32, file: u32, line: u32, column: u32) {
        let moved = offset_bytes != at.offset_bytes;
        if moved {
            self.bytes.push(DW_LNS_ADVANCE_PC);
            self.unsigned(u64::from(offset_bytes - at.offset_bytes));
        }
        let other_file = file != at.file;
        if other_file {
            self.bytes.push(DW_LNS_SET_FILE);
            self.unsigned(u64::from(file) + 1);
        }
        let other_line = line != at.line;
        if other_line {
            self.bytes.push(DW_LNS_ADVANCE_LINE);
            leb::signed(&mut self.bytes, i64::from(line) - i64::from(at.line));
        }
        self.bytes.push(DW_LNS_SET_COLUMN);
        self.unsigned(u64::from(column));
        self.bytes.push(DW_LNS_COPY);
        *at = Place { offset_bytes, file, line };
    }

    /// The offset of this object's part of another debug section, which is its start.
    fn section_offset(&mut self, section: Section) {
        let relocation = Relocation { offset_bytes: self.bytes.len() as u32, target: Target::Section(section), addend: 0 };
        self.relocations.push(relocation);
        self.u32(0);
    }

    /// Begins a part that states its own length in four bytes; `end_length` fills the length in.
    fn begin_length(&mut self) -> usize {
        self.u32(0);
        self.bytes.len()
    }

    fn end_length(&mut self, begun: usize) {
        let length = (self.bytes.len() - begun) as u32;
        self.bytes[begun - 4..begun].copy_from_slice(&length.to_le_bytes());
    }
}

/// What a line-table sequence's state machine holds after a row: the registers a later row moves from.
struct Place {
    offset_bytes: u32,
    file: u32,
    line: u32,
}

pub(super) struct Sections {
    pub(super) abbreviations: Vec<u8>,
    pub(super) information: Contents,
    pub(super) ranges: Contents,
    pub(super) lines: Contents,
}

/// `files` are the source files the functions lie in; a function's `file` is an index into it.
pub(super) fn write(unit_name: &str, debug: &DebugUnit, files: &[&str], functions: &[Described<'_>]) -> Sections {
    Sections {
        abbreviations: abbreviations(),
        information: information(unit_name, debug, functions),
        ranges: ranges(functions),
        lines: lines(files, functions),
    }
}

fn abbreviations() -> Vec<u8> {
    let unit = [
        (DW_AT_PRODUCER, DW_FORM_STRING),
        (DW_AT_LANGUAGE, DW_FORM_DATA2),
        (DW_AT_NAME, DW_FORM_STRING),
        (DW_AT_COMP_DIR, DW_FORM_STRING),
        (DW_AT_STMT_LIST, DW_FORM_SEC_OFFSET),
        (DW_AT_LOW_PC, DW_FORM_ADDR),
        (DW_AT_RANGES, DW_FORM_SEC_OFFSET),
    ];
    let function = [
        (DW_AT_LOW_PC, DW_FORM_ADDR),
        (DW_AT_HIGH_PC, DW_FORM_DATA4),
        (DW_AT_LINKAGE_NAME, DW_FORM_STRING),
        (DW_AT_NAME, DW_FORM_STRING),
        (DW_AT_DECL_FILE, DW_FORM_UDATA),
        (DW_AT_DECL_LINE, DW_FORM_UDATA),
    ];

    let mut bytes = Vec::new();
    let declarations = [(UNIT_ABBREVIATION, DW_TAG_COMPILE_UNIT, true, &unit[..]), (FUNCTION_ABBREVIATION, DW_TAG_SUBPROGRAM, false, &function[..])];
    for (code, tag, has_children, attributes) in declarations {
        leb::unsigned(&mut bytes, code);
        leb::unsigned(&mut bytes, tag);
        bytes.push(u8::from(has_children));
        for &(attribute, form) in attributes {
            leb::unsigned(&mut bytes, attribute);
            leb::unsigned(&mut bytes, form);
        }
        bytes.extend_from_slice(&[0, 0]);
    }
    bytes.push(0);
    bytes
}

fn information(unit_name: &str, debug: &DebugUnit, functions: &[Described<'_>]) -> Contents {
    let mut out = Contents::default();
    let unit = out.begin_length();
    out.u16(VERSION);
    out.section_offset(Section::Abbreviations);
    out.bytes.push(ADDRESS_BYTES);

    out.unsigned(UNIT_ABBREVIATION);
    out.string(&debug.producer);
    out.u16(DW_LANG_RUST);
    out.string(unit_name);
    out.string(&debug.directory);
    out.section_offset(Section::Lines);
    // The unit's base address is zero: its functions are scattered, and the range list names each.
    out.u32(0);
    out.section_offset(Section::Ranges);

    for function in functions {
        out.unsigned(FUNCTION_ABBREVIATION);
        out.address(function, 0);
        out.u32(function.body.size_bytes);
        out.string(function.name);
        out.string(function.name);
        out.unsigned(u64::from(function.file) + 1);
        out.unsigned(u64::from(function.line));
    }
    // The end of the unit's children.
    out.bytes.push(0);
    out.end_length(unit);
    out
}

fn ranges(functions: &[Described<'_>]) -> Contents {
    let mut out = Contents::default();
    for function in functions {
        out.address(function, 0);
        out.address(function, function.body.size_bytes);
    }
    out.u32(0);
    out.u32(0);
    out
}

fn lines(files: &[&str], functions: &[Described<'_>]) -> Contents {
    let mut out = Contents::default();
    let unit = out.begin_length();
    out.u16(VERSION);
    let header = out.begin_length();
    // One byte is the smallest instruction, one operation an instruction, and every row begins a statement.
    out.bytes.extend_from_slice(&[1, 1, 1]);
    // The special opcodes' line base and range, which this writer never uses, and the first special opcode.
    out.bytes.extend_from_slice(&[(-5i8) as u8, 14, STANDARD_OPCODE_OPERANDS.len() as u8 + 1]);
    out.bytes.extend_from_slice(&STANDARD_OPCODE_OPERANDS);
    // No include directories: every file is relative to the compilation directory, which is directory 0.
    out.bytes.push(0);
    for file in files {
        out.string(file);
        out.bytes.extend_from_slice(&[0, 0, 0]);
    }
    out.bytes.push(0);
    out.end_length(header);

    // One sequence per function, because the linker may move or drop each on its own. A sequence starts from
    // file 1, line 1, and is a row at the function's first byte with the function's own place, a row wherever the
    // code of an instruction from another place starts, then the end of the function.
    for function in functions {
        out.bytes.extend_from_slice(&[0, 1 + ADDRESS_BYTES, DW_LNE_SET_ADDRESS]);
        out.address(function, 0);
        let mut at = Place { offset_bytes: 0, file: 0, line: 1 };
        out.row(&mut at, 0, function.file, function.line, function.column);
        for row in &function.rows {
            out.row(&mut at, row.offset_bytes, row.file, row.line, row.column);
        }
        out.bytes.push(DW_LNS_ADVANCE_PC);
        out.unsigned(u64::from(function.body.size_bytes - at.offset_bytes));
        out.bytes.extend_from_slice(&[0, 1, DW_LNE_END_SEQUENCE]);
    }
    out.end_length(unit);
    out
}
