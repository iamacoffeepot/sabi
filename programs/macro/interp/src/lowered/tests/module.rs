//! Modules written by hand, byte by byte, for the rewriting's tests. No reader of the text format is among the
//! dependencies, and none is added for tests; each module is validated with exception handling before it is
//! rewritten, so a case cannot pass on a module that was never well formed.

use super::super::leb::write_unsigned;

/// The instructions and type codes the cases use.
pub mod op {
    pub const UNREACHABLE: u8 = 0x00;
    pub const BLOCK: u8 = 0x02;
    pub const LOOP: u8 = 0x03;
    /// The older proposal's `try`, which the rewriting refuses.
    pub const TRY: u8 = 0x06;
    pub const THROW: u8 = 0x08;
    pub const THROW_REF: u8 = 0x0a;
    pub const END: u8 = 0x0b;
    pub const RETURN: u8 = 0x0f;
    pub const CALL: u8 = 0x10;
    pub const CALL_INDIRECT: u8 = 0x11;
    pub const DROP: u8 = 0x1a;
    pub const TRY_TABLE: u8 = 0x1f;
    pub const LOCAL_GET: u8 = 0x20;
    pub const LOCAL_SET: u8 = 0x21;
    pub const GLOBAL_GET: u8 = 0x23;
    pub const GLOBAL_SET: u8 = 0x24;
    pub const I32_CONST: u8 = 0x41;
    pub const I32_ADD: u8 = 0x6a;
    pub const I32_MUL: u8 = 0x6c;
    /// The prefix of the SIMD opcodes, each followed by its number: `i8x16.splat` 0x0f, `i8x16.extract_lane_s`
    /// 0x15 (and its lane), `i8x16.add` 0x6e.
    pub const SIMD: u8 = 0xfd;

    pub const I32: u8 = 0x7f;
    pub const I64: u8 = 0x7e;
    pub const V128: u8 = 0x7b;
    pub const EXNREF: u8 = 0x69;
    pub const EMPTY: u8 = 0x40;

    /// A `try_table` clause that catches the one tag and hands its label the payload.
    pub const CATCH: u8 = 0x00;
    /// A clause that catches everything and hands its label nothing.
    pub const CATCH_ALL: u8 = 0x02;
    /// A clause that catches everything and hands its label the exception reference.
    pub const CATCH_ALL_REF: u8 = 0x03;

    pub const EXPORT_FUNCTION: u8 = 0x00;
    pub const EXPORT_GLOBAL: u8 = 0x03;
    pub const EXPORT_TAG: u8 = 0x04;
}

/// The parts of one module, written in the binary format's section order by [`Module::bytes`].
pub struct Module {
    /// Each a whole function type, as [`function_type`] writes it.
    pub types: Vec<Vec<u8>>,
    /// Each function's type and body, as [`body`] writes it.
    pub functions: Vec<(u32, Vec<u8>)>,
    /// The functions of a table of `funcref` from slot 0; no table when empty.
    pub table: Vec<u32>,
    /// The type of each tag.
    pub tags: Vec<u32>,
    /// Each a whole global, type and initialiser.
    pub globals: Vec<Vec<u8>>,
    /// Name, kind and index.
    pub exports: Vec<(&'static str, u8, u32)>,
    /// The start function, for a module that has one.
    pub start: Option<u32>,
}

impl Module {
    pub fn bytes(&self) -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();

        section(&mut module, 1, vector(self.types.iter().cloned()));
        section(&mut module, 3, vector(self.functions.iter().map(|(ty, _)| unsigned(*ty))));
        if !self.table.is_empty() {
            let limits = [vec![0x70, 0x00], unsigned(self.table.len() as u32)].concat();
            section(&mut module, 4, vector([limits]));
        }
        if !self.tags.is_empty() {
            section(&mut module, 13, vector(self.tags.iter().map(|ty| [vec![0x00], unsigned(*ty)].concat())));
        }
        if !self.globals.is_empty() {
            section(&mut module, 6, vector(self.globals.iter().cloned()));
        }
        let exports = self.exports.iter().map(|(name, kind, index)| {
            [unsigned(name.len() as u32), name.as_bytes().to_vec(), vec![*kind], unsigned(*index)].concat()
        });
        section(&mut module, 7, vector(exports));
        if let Some(start) = self.start {
            section(&mut module, 8, unsigned(start));
        }
        if !self.table.is_empty() {
            let functions = vector(self.table.iter().map(|function| unsigned(*function)));
            let segment = [vec![0x00, op::I32_CONST, 0x00, op::END], functions].concat();
            section(&mut module, 9, vector([segment]));
        }
        section(&mut module, 10, vector(self.functions.iter().map(|(_, body)| [unsigned(body.len() as u32), body.clone()].concat())));

        module
    }
}

pub fn function_type(params: &[u8], results: &[u8]) -> Vec<u8> {
    [&[0x60], &unsigned(params.len() as u32)[..], params, &unsigned(results.len() as u32)[..], results].concat()
}

/// A function body: its locals as the binary format declares them (`&[0]` for none), its code, and the `end`
/// that closes it.
pub fn body(locals: &[u8], code: &[&[u8]]) -> Vec<u8> {
    [locals, &code.concat()[..], &[op::END]].concat()
}

/// A mutable `i32` global that starts as zero.
pub fn global_i32() -> Vec<u8> {
    vec![op::I32, 0x01, op::I32_CONST, 0x00, op::END]
}

fn section(module: &mut Vec<u8>, id: u8, content: Vec<u8>) {
    module.push(id);
    write_unsigned(module, content.len() as u32);
    module.extend_from_slice(&content);
}

fn vector(items: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
    let items: Vec<Vec<u8>> = items.into_iter().collect();

    [unsigned(items.len() as u32), items.concat()].concat()
}

fn unsigned(value: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    write_unsigned(&mut bytes, value);

    bytes
}
