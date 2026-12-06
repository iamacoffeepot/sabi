//! One function body rewritten: `try_table` to `block`, `throw` and `throw_ref` to a branch or a return, and a
//! test after each call that may have left with an exception on its way.

use wasmparser::{AbstractHeapType, BlockType, Catch, FunctionBody, HeapType, Operator, RefType, ValType};

use super::leb::{write_signed, write_unsigned};
use super::{BLOCK_EMPTY, OP_BLOCK, OP_BR, OP_END, OP_GLOBAL_GET, OP_GLOBAL_SET, OP_I32_CONST, OP_IF, OP_RETURN, Read, TYPE_I32, unreadable};

/// A block the place being rewritten is inside of.
enum Frame {
    /// A `block`, `loop` or `if`.
    Plain,
    /// A `try_table`, with its clauses.
    Catching(Vec<Catch>),
}

/// One function body being rewritten into `out`.
pub(super) struct Function<'a, 'b> {
    read: &'a Read<'a>,
    module: &'a [u8],
    results: &'a [ValType],
    /// The blocks around the place, innermost last.
    frames: Vec<Frame>,
    out: &'b mut Vec<u8>,
}

impl<'a, 'b> Function<'a, 'b> {
    pub(super) fn new(read: &'a Read<'a>, module: &'a [u8], results: &'a [ValType], out: &'b mut Vec<u8>) -> Self {
        Function { read, module, results, frames: Vec::new(), out }
    }

    pub(super) fn rewrite(mut self, body: &FunctionBody<'_>) -> Result<(), String> {
        let mut locals = body.get_locals_reader().map_err(unreadable)?;
        write_unsigned(self.out, locals.get_count());
        for _ in 0..locals.get_count() {
            let from = locals.original_position();
            let (count, ty) = locals.read().map_err(unreadable)?;
            if is_exception(ty) {
                write_unsigned(self.out, count);
                self.out.push(TYPE_I32);
            } else {
                self.out.extend_from_slice(&self.module[from..locals.original_position()]);
            }
        }

        let mut operators = body.get_operators_reader().map_err(unreadable)?;
        while !operators.eof() {
            let from = operators.original_position();
            let operator = operators.read().map_err(unreadable)?;
            let as_it_is = &self.module[from..operators.original_position()];

            self.operator(operator, as_it_is)?;
        }

        Ok(())
    }

    fn operator(&mut self, operator: Operator<'_>, as_it_is: &[u8]) -> Result<(), String> {
        match operator {
            Operator::Block { blockty } | Operator::Loop { blockty } | Operator::If { blockty } => {
                self.frames.push(Frame::Plain);
                self.opening(as_it_is[0], blockty, as_it_is)?;
            }
            Operator::TryTable { try_table } => {
                self.opening(OP_BLOCK, try_table.ty, &[])?;
                self.frames.push(Frame::Catching(try_table.catches));
            }
            Operator::End => {
                // The last `end` closes the function itself, which is no frame.
                self.frames.pop();
                self.out.extend_from_slice(as_it_is);
            }
            Operator::Throw { .. } | Operator::ThrowRef => {
                self.global(OP_GLOBAL_SET, self.read.payload());
                self.out.extend_from_slice(&[OP_I32_CONST, 0x01]);
                self.global(OP_GLOBAL_SET, self.read.pending());
                self.leave_for_the_handler(0)?;
            }
            Operator::Call { function_index } => {
                self.out.extend_from_slice(as_it_is);
                // An imported function is the host's, and the host throws nothing.
                if function_index >= self.read.imported_functions {
                    self.look_after_a_call()?;
                }
            }
            Operator::CallIndirect { .. } => {
                self.out.extend_from_slice(as_it_is);
                self.look_after_a_call()?;
            }
            Operator::Try { .. } | Operator::Catch { .. } | Operator::CatchAll | Operator::Delegate { .. } | Operator::Rethrow { .. } => {
                return Err("it uses the older exception instructions (try, catch, rethrow, delegate)".to_string());
            }
            Operator::ReturnCall { .. } | Operator::ReturnCallIndirect { .. } | Operator::CallRef { .. } | Operator::ReturnCallRef { .. } => {
                return Err("it calls in a way the rewriting does not follow (a tail call or a call through a reference)".to_string());
            }
            Operator::TypedSelect { ty } if is_exception(ty) => {
                return Err("it selects between exception references".to_string());
            }
            Operator::RefNull { hty } if is_exception_heap(hty) => {
                return Err("it makes a null exception reference".to_string());
            }
            _ => self.out.extend_from_slice(as_it_is),
        }

        Ok(())
    }

    /// Writes the instruction that opens a block of type `ty`: as it was when the type holds no exception
    /// reference and the instruction stays what it was, and with `i32` in the reference's place otherwise.
    fn opening(&mut self, instruction: u8, ty: BlockType, as_it_is: &[u8]) -> Result<(), String> {
        match ty {
            BlockType::Type(value) if is_exception(value) => self.out.extend_from_slice(&[instruction, TYPE_I32]),
            _ if !as_it_is.is_empty() => self.out.extend_from_slice(as_it_is),
            BlockType::Empty => self.out.extend_from_slice(&[instruction, BLOCK_EMPTY]),
            BlockType::Type(value) => {
                self.out.push(instruction);
                self.out.extend_from_slice(value_type(value)?);
            }
            BlockType::FuncType(index) => {
                self.out.push(instruction);
                write_signed(self.out, i64::from(index));
            }
        }

        Ok(())
    }

    fn global(&mut self, instruction: u8, global: u32) {
        self.out.push(instruction);
        write_unsigned(self.out, global);
    }

    /// After a call: when an exception is on its way, go where it is caught.
    fn look_after_a_call(&mut self) -> Result<(), String> {
        self.global(OP_GLOBAL_GET, self.read.pending());
        self.out.extend_from_slice(&[OP_IF, BLOCK_EMPTY]);
        self.leave_for_the_handler(1)?;
        self.out.push(OP_END);

        Ok(())
    }

    /// With an exception on its way: branch to the label of the innermost `try_table`'s first clause, with what
    /// that clause hands its label; or, with no `try_table` around, leave the function, whose caller looks next.
    /// `deeper` is how many blocks this code itself is inside of, beyond the frames.
    fn leave_for_the_handler(&mut self, deeper: u32) -> Result<(), String> {
        let catching = self.frames.iter().rev().enumerate().find_map(|(inside, frame)| match frame {
            Frame::Catching(clauses) => clauses.first().map(|clause| (inside, *clause)),
            Frame::Plain => None,
        });

        let Some((inside, clause)) = catching else {
            for result in self.results {
                self.out.extend_from_slice(zero(*result)?);
            }
            self.out.push(OP_RETURN);
            return Ok(());
        };

        let (label, payloads) = match clause {
            Catch::All { label } => (label, 0),
            Catch::One { label, .. } | Catch::AllRef { label } => (label, 1),
            Catch::OneRef { label, .. } => (label, 2),
        };

        // It is caught: nothing is on its way any more.
        self.out.extend_from_slice(&[OP_I32_CONST, 0x00]);
        self.global(OP_GLOBAL_SET, self.read.pending());
        for _ in 0..payloads {
            self.global(OP_GLOBAL_GET, self.read.payload());
        }
        // A clause's label counts from outside its `try_table`; from here that is past the frames inside the
        // `try_table`, the `try_table` itself, and the blocks of this code.
        let inside = u32::try_from(inside).map_err(|error| error.to_string())?;
        self.out.push(OP_BR);
        write_unsigned(self.out, label + inside + 1 + deeper);

        Ok(())
    }
}

pub(super) fn is_exception(ty: ValType) -> bool {
    match ty {
        ValType::Ref(reference) => is_exception_heap(reference.heap_type()),
        _ => false,
    }
}

fn is_exception_heap(ty: HeapType) -> bool {
    matches!(ty, HeapType::Abstract { ty: AbstractHeapType::Exn | AbstractHeapType::NoExn, .. })
}

/// The bytes of a `try_table`'s one-value type, for the `block` that takes its place.
fn value_type(ty: ValType) -> Result<&'static [u8], String> {
    match ty {
        ValType::I32 => Ok(&[0x7f]),
        ValType::I64 => Ok(&[0x7e]),
        ValType::F32 => Ok(&[0x7d]),
        ValType::F64 => Ok(&[0x7c]),
        ValType::V128 => Ok(&[0x7b]),
        ValType::Ref(reference) if reference == RefType::FUNCREF => Ok(&[0x70]),
        ValType::Ref(reference) if reference == RefType::EXTERNREF => Ok(&[0x6f]),
        ValType::Ref(_) => Err("a try_table of it yields a reference the rewriting cannot write".to_string()),
    }
}

/// Instructions that leave a zero of type `ty`: what a function "returns" while an exception is on its way.
fn zero(ty: ValType) -> Result<&'static [u8], String> {
    match ty {
        ValType::I32 => Ok(&[0x41, 0x00]),
        ValType::I64 => Ok(&[0x42, 0x00]),
        ValType::F32 => Ok(&[0x43, 0, 0, 0, 0]),
        ValType::F64 => Ok(&[0x44, 0, 0, 0, 0, 0, 0, 0, 0]),
        ValType::Ref(reference) if reference == RefType::FUNCREF => Ok(&[0xd0, 0x70]),
        ValType::Ref(reference) if reference == RefType::EXTERNREF => Ok(&[0xd0, 0x6f]),
        ValType::V128 | ValType::Ref(_) => Err("it returns a value the rewriting has no zero for".to_string()),
    }
}
