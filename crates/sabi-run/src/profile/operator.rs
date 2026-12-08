//! One instruction of a function body: how many bytes it takes, the fuel Wasmtime charges for it before it runs,
//! and whether the instructions after it start a new straight run.
//!
//! The fuel is Wasmtime's default operator cost (`wasmtime-environ`, `default_operator_cost`): nothing for `nop`,
//! `drop`, `block`, `loop`, `unreachable`, `return`, `else` and `end`, one for every other instruction. The bulk
//! instructions also cost one for each byte or element they move, which only the run knows: [`Operator::bulk`]
//! marks them, and the count is their last operand.

use super::reader::Reader;

/// What the instrumentation needs to know of one instruction.
pub struct Operator {
    /// The flat fuel Wasmtime charges for it.
    pub cost: u64,
    /// The instructions after it are a new straight run: it branches, may not fall through, or is a place a branch
    /// lands (the start of a loop or an arm, the point after an `end`), or it calls out and may not come back.
    pub splits: bool,
    /// It costs one more for each unit its last operand, an `i32` count, names.
    pub bulk: bool,
}

impl Operator {
    const fn plain() -> Self {
        Self { cost: 1, splits: false, bulk: false }
    }

    const fn free() -> Self {
        Self { cost: 0, splits: false, bulk: false }
    }

    const fn branch(cost: u64) -> Self {
        Self { cost, splits: true, bulk: false }
    }

    const fn bulk() -> Self {
        Self { cost: 1, splits: false, bulk: true }
    }
}

/// Reads one instruction at the cursor.
///
/// # Errors
///
/// An instruction this reader does not know (the GC proposal's and the legacy exception instructions), or bytes
/// that end inside one.
pub fn read(reader: &mut Reader<'_>) -> Result<Operator, String> {
    let at = reader.at();
    let opcode = reader.byte()?;
    let operator = match opcode {
        0x00 | 0x0f | 0x05 | 0x0b => Operator::branch(0),
        0x01 | 0x1a => Operator::free(),
        0x02 => {
            block_type(reader)?;
            Operator::free()
        }
        0x03 => {
            block_type(reader)?;
            Operator::branch(0)
        }
        0x04 => {
            block_type(reader)?;
            Operator::branch(1)
        }
        0x08 | 0x0c | 0x0d | 0x10 | 0x12 | 0x14 | 0x15 | 0xd5 | 0xd6 => {
            reader.index()?;
            Operator::branch(1)
        }
        0x0a => Operator::branch(1),
        0x0e => {
            let count = reader.index()?;
            for _ in 0..=count {
                reader.index()?;
            }
            Operator::branch(1)
        }
        0x11 | 0x13 => {
            reader.index()?;
            reader.index()?;
            Operator::branch(1)
        }
        0x1b | 0xd1 | 0xd3 | 0xd4 | 0x45..=0xc4 => Operator::plain(),
        0x1c => {
            let count = reader.index()?;
            for _ in 0..count {
                value_type(reader)?;
            }
            Operator::plain()
        }
        0x1f => {
            block_type(reader)?;
            let count = reader.index()?;
            for _ in 0..count {
                let kind = reader.byte()?;
                if kind < 2 {
                    reader.index()?;
                }
                reader.index()?;
            }
            Operator::branch(1)
        }
        0x20..=0x26 | 0x3f | 0x40 | 0xd2 => {
            reader.index()?;
            Operator::plain()
        }
        0x28..=0x3e => {
            memory_argument(reader)?;
            Operator::plain()
        }
        0x41 | 0x42 | 0xd0 => {
            reader.signed()?;
            Operator::plain()
        }
        0x43 => {
            reader.take(4)?;
            Operator::plain()
        }
        0x44 => {
            reader.take(8)?;
            Operator::plain()
        }
        0xfc => miscellaneous(reader, at)?,
        0xfd => vector(reader, at)?,
        0xfe => atomic(reader)?,
        _ => return Err(format!("instruction 0x{opcode:02x} at byte {at} is not one this profiler reads")),
    };
    Ok(operator)
}

/// The `0xfc` instructions: saturating truncations, bulk memory and table instructions.
fn miscellaneous(reader: &mut Reader<'_>, at: usize) -> Result<Operator, String> {
    let code = reader.index()?;
    let operator = match code {
        0..=7 => Operator::plain(),
        8 | 10 | 12 | 14 => {
            reader.index()?;
            reader.index()?;
            Operator::bulk()
        }
        9 | 13 | 16 => {
            reader.index()?;
            Operator::plain()
        }
        11 | 15 | 17 => {
            reader.index()?;
            Operator::bulk()
        }
        _ => return Err(format!("instruction 0xfc {code} at byte {at} is not one this profiler reads")),
    };
    Ok(operator)
}

/// The `0xfd` instructions of fixed-width SIMD and relaxed SIMD.
fn vector(reader: &mut Reader<'_>, at: usize) -> Result<Operator, String> {
    let code = reader.index()?;
    match code {
        0..=11 | 92 | 93 => memory_argument(reader)?,
        12 | 13 => {
            reader.take(16)?;
        }
        21..=34 => {
            reader.byte()?;
        }
        84..=91 => {
            memory_argument(reader)?;
            reader.byte()?;
        }
        14..=20 | 35..=83 | 94..=275 => {}
        _ => return Err(format!("instruction 0xfd {code} at byte {at} is not one this profiler reads")),
    }
    Ok(Operator::plain())
}

/// The `0xfe` instructions of the threads proposal.
fn atomic(reader: &mut Reader<'_>) -> Result<Operator, String> {
    let code = reader.index()?;
    if code == 3 {
        reader.byte()?;
    } else {
        memory_argument(reader)?;
    }
    Ok(Operator::plain())
}

fn memory_argument(reader: &mut Reader<'_>) -> Result<(), String> {
    let alignment = reader.index()?;
    if alignment & 0x40 != 0 {
        reader.index()?;
    }
    reader.unsigned()?;
    Ok(())
}

/// A block type: empty, one value type, or a type index as a signed 33-bit number whose first byte has been read.
fn block_type(reader: &mut Reader<'_>) -> Result<(), String> {
    let first = reader.byte()?;
    let reference = first == 0x63 || first == 0x64;
    let continued = first & 0x80 != 0;
    if reference || continued {
        reader.signed()?;
    }
    Ok(())
}

/// A value type: one byte, or a reference type with a heap type after it.
pub fn value_type(reader: &mut Reader<'_>) -> Result<(), String> {
    let first = reader.byte()?;
    if first == 0x63 || first == 0x64 {
        reader.signed()?;
    }
    Ok(())
}
