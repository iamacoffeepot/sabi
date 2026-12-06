//! A function body or constant expression walked instruction by instruction and written again, every number at its
//! shortest length and every function index held apart, so bodies can be compared without their callees and written
//! with their callees renumbered.
//!
//! The walk knows the immediates of every instruction it accepts and refuses any other. Over a function body it runs
//! beside `wasmparser`'s reader: both must find every instruction at the same bytes and the same function index in
//! the same instructions, or the pass is not run. A misread immediate could otherwise change a program silently.

use crate::Refusal;
use crate::leb;
use wasmparser::BinaryReader;
use wasmparser::FunctionBody;
use wasmparser::Operator;

/// A body written again at shortest length, with its function indices held apart.
pub struct Template {
    /// The bytes, with nothing where each function index goes.
    pub bytes: Vec<u8>,
    /// Where each function index goes, in order.
    pub cuts: Vec<Cut>,
}

/// One function index in a body.
pub struct Cut {
    /// Where in [`Template::bytes`] the index goes.
    pub at: usize,
    pub function: u32,
    pub reference: Reference,
}

/// How a body names a function.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Reference {
    /// `call` or `return_call`: a direct call, which a fold may send to an equal function.
    Call,
    /// `ref.func`: the function's address is taken, so the function is never folded.
    Address,
}

impl Template {
    /// Writes the body with each function index replaced by its new number.
    pub fn write(&self, renumbered: &[u32], out: &mut Vec<u8>) {
        let mut from = 0;
        for cut in &self.cuts {
            out.extend_from_slice(&self.bytes[from..cut.at]);
            leb::write_unsigned(out, u64::from(renumbered[cut.function as usize]));
            from = cut.at;
        }
        out.extend_from_slice(&self.bytes[from..]);
    }

    /// Where the function indices go, to compare two bodies by their shape.
    pub fn cut_positions(&self) -> Vec<usize> {
        self.cuts.iter().map(|cut| cut.at).collect()
    }
}

/// Walks a whole function body: its locals, then its instructions to the end of `input`.
pub fn function_body(input: &[u8]) -> Result<Template, Refusal> {
    let mut walker = Walker::new(input, 0);
    let groups = walker.unsigned()?;
    for _ in 0..groups {
        walker.unsigned()?;
        walker.value_type()?;
    }

    let mut operators = FunctionBody::new(BinaryReader::new(input, 0)).get_operators_reader()?;
    if operators.original_position() != walker.at as u64 {
        return Err(Refusal::unsupported("the walk and the reader disagree on where a body's locals end"));
    }

    while walker.at < input.len() {
        let start = walker.at;
        let cuts_before = walker.template.cuts.len();
        walker.instruction()?;

        let (operator, offset) = operators.read_with_offset()?;
        let same_start = offset == start as u64;
        let same_end = operators.original_position() == walker.at as u64;
        let same_functions = same_function_indices(&operator, &walker.template.cuts[cuts_before..]);
        let agrees = same_start && same_end && same_functions;
        if !agrees {
            return Err(Refusal::unsupported(format!("the walk and the reader disagree at byte {start} of a body")));
        }
    }
    operators.finish()?;
    Ok(walker.template)
}

/// Walks a constant expression starting at `at`, through its `end`, and moves `at` past it.
pub fn constant_expression(input: &[u8], at: &mut usize) -> Result<Template, Refusal> {
    let mut walker = Walker::new(input, *at);
    loop {
        let opcode = walker.instruction()?;
        if opcode == END {
            break;
        }
    }
    *at = walker.at;
    Ok(walker.template)
}

const END: u8 = 0x0b;

/// Whether the reader's instruction names the function indices the walk cut out of it.
fn same_function_indices(operator: &Operator<'_>, cuts: &[Cut]) -> bool {
    match (operator, cuts) {
        (Operator::Call { function_index } | Operator::ReturnCall { function_index }, [cut]) => {
            cut.function == *function_index && cut.reference == Reference::Call
        }
        (Operator::RefFunc { function_index }, [cut]) => {
            cut.function == *function_index && cut.reference == Reference::Address
        }
        (Operator::Call { .. } | Operator::ReturnCall { .. } | Operator::RefFunc { .. }, _) => false,
        (_, cuts) => cuts.is_empty(),
    }
}

/// Whether a type's first byte is the whole of it: a negative one-byte number, the encoding of every built-in
/// value and heap type. Anything else starts a type index.
fn is_one_byte_type(byte: u8) -> bool {
    byte & 0xc0 == 0x40
}

struct Walker<'a> {
    input: &'a [u8],
    at: usize,
    template: Template,
}

impl<'a> Walker<'a> {
    fn new(input: &'a [u8], at: usize) -> Self {
        Walker { input, at, template: Template { bytes: Vec::new(), cuts: Vec::new() } }
    }

    fn peek(&self) -> Result<u8, Refusal> {
        self.input.get(self.at).copied().ok_or_else(|| Refusal::unsupported("an instruction runs past its body"))
    }

    fn byte(&mut self) -> Result<u8, Refusal> {
        let byte = self.peek()?;
        self.at += 1;
        self.template.bytes.push(byte);
        Ok(byte)
    }

    fn bytes(&mut self, count: usize) -> Result<(), Refusal> {
        let end = self.at + count;
        let run =
            self.input.get(self.at..end).ok_or_else(|| Refusal::unsupported("an immediate runs past its body"))?;
        self.template.bytes.extend_from_slice(run);
        self.at = end;
        Ok(())
    }

    fn unsigned(&mut self) -> Result<u64, Refusal> {
        let value = leb::read_unsigned(self.input, &mut self.at)?;
        leb::write_unsigned(&mut self.template.bytes, value);
        Ok(value)
    }

    fn signed(&mut self) -> Result<(), Refusal> {
        let value = leb::read_signed(self.input, &mut self.at)?;
        leb::write_signed(&mut self.template.bytes, value);
        Ok(())
    }

    fn function(&mut self, reference: Reference) -> Result<(), Refusal> {
        let function = leb::read_index(self.input, &mut self.at)?;
        self.template.cuts.push(Cut { at: self.template.bytes.len(), function, reference });
        Ok(())
    }

    fn memory_argument(&mut self) -> Result<(), Refusal> {
        // Bit 6 of the alignment says a memory index follows; the offset comes last.
        let alignment = self.unsigned()?;
        if alignment & 0x40 != 0 {
            self.unsigned()?;
        }
        self.unsigned()?;
        Ok(())
    }

    fn heap_type(&mut self) -> Result<(), Refusal> {
        const SHARED: u8 = 0x65;
        let first = self.peek()?;
        if first == SHARED {
            self.byte()?;
            self.byte()?;
        } else if is_one_byte_type(first) {
            self.byte()?;
        } else {
            self.signed()?;
        }
        Ok(())
    }

    fn value_type(&mut self) -> Result<(), Refusal> {
        const NULLABLE_REFERENCE: u8 = 0x63;
        const REFERENCE: u8 = 0x64;
        let first = self.byte()?;
        if first == NULLABLE_REFERENCE || first == REFERENCE {
            self.heap_type()?;
        }
        Ok(())
    }

    fn block_type(&mut self) -> Result<(), Refusal> {
        // The empty type (0x40) and every value type are one negative byte; anything else is a type index.
        let first = self.peek()?;
        if is_one_byte_type(first) {
            self.value_type()
        } else {
            self.signed()
        }
    }

    /// Walks one instruction and returns its opcode.
    fn instruction(&mut self) -> Result<u8, Refusal> {
        let opcode = self.byte()?;
        match opcode {
            0x00 | 0x01 | 0x05 | 0x0a | 0x0b | 0x0f | 0x1a | 0x1b | 0xd1 | 0xd3 | 0xd4 | 0x45..=0xc4 => {}
            0x02..=0x04 => self.block_type()?,
            0x08 | 0x0c | 0x0d | 0x14 | 0x15 | 0x20..=0x26 | 0x3f | 0x40 | 0xd5 | 0xd6 => {
                self.unsigned()?;
            }
            0x0e => {
                let targets = self.unsigned()?;
                for _ in 0..=targets {
                    self.unsigned()?;
                }
            }
            0x10 | 0x12 => self.function(Reference::Call)?,
            0xd2 => self.function(Reference::Address)?,
            0x11 | 0x13 => {
                self.unsigned()?;
                self.unsigned()?;
            }
            0x1c => {
                let types = self.unsigned()?;
                for _ in 0..types {
                    self.value_type()?;
                }
            }
            0x1f => self.try_table()?,
            0x28..=0x3e => self.memory_argument()?,
            0x41 | 0x42 => self.signed()?,
            0x43 => self.bytes(4)?,
            0x44 => self.bytes(8)?,
            0xd0 => self.heap_type()?,
            0xfc => self.miscellaneous()?,
            0xfd => self.vector()?,
            0xfe => self.atomic()?,
            _ => return Err(Refusal::unsupported(format!("opcode {opcode:#04x}"))),
        }
        Ok(opcode)
    }

    fn try_table(&mut self) -> Result<(), Refusal> {
        self.block_type()?;
        let catches = self.unsigned()?;
        for _ in 0..catches {
            match self.byte()? {
                // `catch` and `catch_ref`: a tag, then a label.
                0x00 | 0x01 => {
                    self.unsigned()?;
                    self.unsigned()?;
                }
                // `catch_all` and `catch_all_ref`: a label.
                0x02 | 0x03 => {
                    self.unsigned()?;
                }
                kind => return Err(Refusal::unsupported(format!("catch kind {kind:#04x}"))),
            }
        }
        Ok(())
    }

    fn miscellaneous(&mut self) -> Result<(), Refusal> {
        let operation = self.unsigned()?;
        let indices = match operation {
            // The saturating truncations.
            0..=7 => 0,
            // `memory.init`, `memory.copy`, `table.init`, `table.copy`.
            8 | 10 | 12 | 14 => 2,
            // `data.drop`, `memory.fill`, `elem.drop`, `table.grow`, `table.size`, `table.fill`.
            9 | 11 | 13 | 15..=17 => 1,
            _ => return Err(Refusal::unsupported(format!("opcode 0xfc {operation}"))),
        };
        for _ in 0..indices {
            self.unsigned()?;
        }
        Ok(())
    }

    fn vector(&mut self) -> Result<(), Refusal> {
        let operation = self.unsigned()?;
        match operation {
            // Loads and stores, and the zero-extending loads.
            0..=11 | 92 | 93 => self.memory_argument(),
            // `v128.const` and `i8x16.shuffle`.
            12 | 13 => self.bytes(16),
            // Lane extracts and replaces.
            21..=34 => self.bytes(1),
            // Lane loads and stores.
            84..=91 => {
                self.memory_argument()?;
                self.bytes(1)
            }
            // Everything else up to the relaxed instructions takes no immediate.
            14..=20 | 35..=83 | 94..=0x113 => Ok(()),
            _ => Err(Refusal::unsupported(format!("opcode 0xfd {operation}"))),
        }
    }

    fn atomic(&mut self) -> Result<(), Refusal> {
        let operation = self.unsigned()?;
        match operation {
            // `atomic.fence` and its reserved byte.
            0x03 => self.bytes(1),
            0x00..=0x02 | 0x10..=0x4e => self.memory_argument(),
            _ => Err(Refusal::unsupported(format!("opcode 0xfe {operation}"))),
        }
    }
}
