//! A macro program built to unwind, rewritten so that an interpreter with no exception handling runs it.
//!
//! The toolchain compiles unwinding for `wasm32-wasip1` to the exception-handling proposal: one tag, `throw`,
//! `throw_ref`, and `try_table` blocks whose catch clauses name the label a caught exception goes to. `wasmi`
//! refuses a module that holds any of it. This rewriting gives the same behaviour with plain control flow:
//!
//! - two globals are added: whether an exception is on its way, and its payload (the tag's one `i32`);
//! - `throw` and `throw_ref` set them, then go where the exception would be caught: to the label of the innermost
//!   enclosing `try_table`'s first clause, or, when the function has none around the place, out of the function;
//! - after every call that may have left with an exception on its way, the same;
//! - a `try_table` becomes a `block` of the same type, and an exception reference becomes an `i32`, the payload;
//! - every function the host can call (each exported function, and the start function) is reached through a new
//!   function that calls it and traps when an exception is still on its way, as an engine with exception handling
//!   fails a call that an exception leaves. So an exception nothing catches ends the run as a fault, never as an
//!   ordinary return (`entry`).
//!
//! So the stack is unwound one function at a time by ordinary returns, the landing pads the compiler wrote run
//! as they are, and a `catch_unwind` in the program catches. Nothing else of the module changes: no index moves
//! (the new functions and globals come after the module's own), every instruction that is not one of the above is
//! copied byte for byte.
//!
//! What it takes for granted, and refuses a module that differs: exactly one tag, defined in the module and not
//! exported, with one `i32` parameter (so every clause catches every exception, and the first clause of a
//! `try_table` is the one that applies); no exception reference in a function's type; none of the proposal's older
//! instructions; no tail calls. That is what the pinned toolchain writes (`teams/macro-interp/COUPLING.md`).

mod body;
mod entry;
mod leb;
#[cfg(test)]
mod tests;

use std::borrow::Cow;

use wasmparser::{Export, ExternalKind, FuncType, FunctionBody, Parser, Payload, TypeRef, ValType};

use body::{Function, is_exception};
use entry::Entries;
use leb::{unsigned, write_unsigned};

const SECTION_FUNCTION: u8 = 3;
const SECTION_GLOBAL: u8 = 6;
const SECTION_EXPORT: u8 = 7;
const SECTION_START: u8 = 8;
const SECTION_CODE: u8 = 10;
const SECTION_TAG: u8 = 13;

const OP_UNREACHABLE: u8 = 0x00;
const OP_BLOCK: u8 = 0x02;
const OP_IF: u8 = 0x04;
const OP_END: u8 = 0x0b;
const OP_BR: u8 = 0x0c;
const OP_RETURN: u8 = 0x0f;
const OP_CALL: u8 = 0x10;
const OP_LOCAL_GET: u8 = 0x20;
const OP_GLOBAL_GET: u8 = 0x23;
const OP_GLOBAL_SET: u8 = 0x24;
const OP_I32_CONST: u8 = 0x41;
const TYPE_I32: u8 = 0x7f;
const BLOCK_EMPTY: u8 = 0x40;

/// `module` as the interpreter can run it: itself when it holds no exception handling, rewritten when it does.
///
/// # Errors
///
/// What about the module is not what the rewriting takes for granted, or why it could not be read.
pub fn lower(module: &[u8]) -> Result<Cow<'_, [u8]>, String> {
    let read = Read::of(module)?;
    if read.tags == 0 {
        return Ok(Cow::Borrowed(module));
    }
    read.check()?;
    let entries = Entries::of(&read);

    let mut lowered = Vec::with_capacity(module.len() + module.len() / 8);
    lowered.extend_from_slice(&module[..8]);

    let mut at = 8;
    while at < module.len() {
        let id = module[at];
        let (size, size_length) = unsigned(module, at + 1)?;
        let content = at + 1 + size_length..at + 1 + size_length + size as usize;
        let whole = at..content.end;
        if content.end > module.len() {
            return Err("a section runs past the end of the module".to_string());
        }

        match id {
            SECTION_TAG => {}
            SECTION_FUNCTION => section(&mut lowered, id, &entries.functions(&read, &module[content])?),
            SECTION_GLOBAL => section(&mut lowered, id, &read.globals_with_two_more(&module[content])?),
            SECTION_EXPORT => section(&mut lowered, id, &entries.exports(&read)?),
            SECTION_START => section(&mut lowered, id, &entries.start(&module[content])?),
            SECTION_CODE => section(&mut lowered, id, &read.code(module, &entries)?),
            _ => lowered.extend_from_slice(&module[whole.clone()]),
        }
        at = whole.end;
    }

    Ok(Cow::Owned(lowered))
}

/// What the rewriting needs to know of a module before it writes anything.
struct Read<'a> {
    types: Vec<FuncType>,
    /// The type of every function, imported ones first.
    function_types: Vec<u32>,
    imported_functions: u32,
    imported_globals: u32,
    defined_globals: u32,
    has_global_section: bool,
    tags: u32,
    imported_tags: u32,
    tag_types: Vec<u32>,
    exports: Vec<Export<'a>>,
    /// The start function, for a module that has one.
    start: Option<u32>,
    bodies: Vec<FunctionBody<'a>>,
}

impl<'a> Read<'a> {
    fn of(module: &'a [u8]) -> Result<Self, String> {
        let mut read = Read {
            types: Vec::new(),
            function_types: Vec::new(),
            imported_functions: 0,
            imported_globals: 0,
            defined_globals: 0,
            has_global_section: false,
            tags: 0,
            imported_tags: 0,
            tag_types: Vec::new(),
            exports: Vec::new(),
            start: None,
            bodies: Vec::new(),
        };

        for payload in Parser::new(0).parse_all(module) {
            match payload.map_err(unreadable)? {
                Payload::TypeSection(types) => {
                    read.types = types.into_iter_err_on_gc_types().collect::<Result<_, _>>().map_err(unreadable)?;
                }
                Payload::ImportSection(imports) => {
                    for import in imports {
                        match import.map_err(unreadable)?.ty {
                            TypeRef::Func(ty) => {
                                read.function_types.push(ty);
                                read.imported_functions += 1;
                            }
                            TypeRef::Global(_) => read.imported_globals += 1,
                            TypeRef::Tag(_) => {
                                read.tags += 1;
                                read.imported_tags += 1;
                            }
                            TypeRef::Table(_) | TypeRef::Memory(_) => {}
                        }
                    }
                }
                Payload::FunctionSection(functions) => {
                    for ty in functions {
                        read.function_types.push(ty.map_err(unreadable)?);
                    }
                }
                Payload::GlobalSection(globals) => {
                    read.defined_globals = globals.count();
                    read.has_global_section = true;
                }
                Payload::TagSection(tags) => {
                    for tag in tags {
                        read.tag_types.push(tag.map_err(unreadable)?.func_type_idx);
                        read.tags += 1;
                    }
                }
                Payload::ExportSection(exports) => {
                    read.exports = exports.into_iter().collect::<Result<_, _>>().map_err(unreadable)?;
                }
                Payload::StartSection { func, .. } => read.start = Some(func),
                Payload::CodeSectionEntry(body) => read.bodies.push(body),
                _ => {}
            }
        }

        Ok(read)
    }

    /// Refuses a module the rewriting was not written for.
    fn check(&self) -> Result<(), String> {
        if self.imported_tags != 0 || self.tags != 1 {
            return Err(format!("it has {} exception tags, {} of them imported, where one of its own is expected", self.tags, self.imported_tags));
        }
        let tag = self.types.get(self.tag_types[0] as usize).ok_or("its exception tag names a type it does not have")?;
        if tag.params() != [ValType::I32] {
            return Err("its exception tag does not carry exactly one i32".to_string());
        }
        if self.exports.iter().any(|export| export.kind == ExternalKind::Tag) {
            return Err("it exports its exception tag".to_string());
        }
        if self.types.iter().any(|ty| ty.params().iter().chain(ty.results()).any(|value| is_exception(*value))) {
            return Err("a function type of it names an exception reference".to_string());
        }
        if !self.has_global_section {
            return Err("it has no global section to add the exception's two globals to".to_string());
        }

        Ok(())
    }

    /// The global that says an exception is on its way: the first after the module's own.
    fn pending(&self) -> u32 {
        self.imported_globals + self.defined_globals
    }

    /// The global that holds the payload of the exception on its way.
    fn payload(&self) -> u32 {
        self.pending() + 1
    }

    fn globals_with_two_more(&self, content: &[u8]) -> Result<Vec<u8>, String> {
        let (count, count_length) = unsigned(content, 0)?;

        let mut globals = Vec::with_capacity(content.len() + 12);
        write_unsigned(&mut globals, count + 2);
        globals.extend_from_slice(&content[count_length..]);
        for _ in 0..2 {
            // A mutable i32 that starts as zero.
            globals.extend_from_slice(&[TYPE_I32, 0x01, OP_I32_CONST, 0x00, OP_END]);
        }

        Ok(globals)
    }

    /// The type of function `function`, imported or defined.
    fn function_type(&self, function: u32) -> Result<&FuncType, String> {
        let ty = self.function_types.get(function as usize).and_then(|ty| self.types.get(*ty as usize));

        ty.ok_or_else(|| format!("function {function} has no type"))
    }

    fn code(&self, module: &[u8], entries: &Entries) -> Result<Vec<u8>, String> {
        let mut code = Vec::new();
        write_unsigned(&mut code, count(self.bodies.len() + entries.len())?);

        let mut body = Vec::new();
        for (index, original) in self.bodies.iter().enumerate() {
            let function = self.imported_functions + count(index)?;
            let results = self.function_type(function)?.results();

            body.clear();
            Function::new(self, module, results, &mut body)
                .rewrite(original)
                .map_err(|reason| format!("function {function}: {reason}"))?;

            write_unsigned(&mut code, count(body.len())?);
            code.extend_from_slice(&body);
        }

        for wrapper in entries.bodies(self)? {
            write_unsigned(&mut code, count(wrapper.len())?);
            code.extend_from_slice(&wrapper);
        }

        Ok(code)
    }
}

fn section(module: &mut Vec<u8>, id: u8, content: &[u8]) {
    module.push(id);
    write_unsigned(module, content.len() as u32);
    module.extend_from_slice(content);
}

/// A count or size as the module writes it.
fn count(value: usize) -> Result<u32, String> {
    u32::try_from(value).map_err(|error| error.to_string())
}

fn unreadable(error: wasmparser::BinaryReaderError) -> String {
    format!("it could not be read: {error}")
}
