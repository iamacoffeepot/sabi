//! Integers cut out of wider integers and joined back into them: how an access wider or narrower than the pieces
//! under it reads and writes them.
//!
//! Everything is little-endian, as the target is and as every access the pass accepts is: byte `k` of a value is
//! its bits `8k..8k + 8`. The pass remembers what it cut and what it joined, so that a value joined from pieces and
//! cut again at the same places (a struct copied in chunks wider than its fields) is the pieces themselves, and
//! pieces cut from one value and joined again (a struct read from memory and written back) are that value.

use super::vector::cast;
use cranelift_codegen::cursor::FuncCursor;
use cranelift_codegen::ir::{InstBuilder, Type, Value};
use std::collections::BTreeMap;

/// One piece under an access: where it starts in the slot, and the value it holds.
#[derive(Clone, Copy)]
pub(super) struct Held {
    pub(super) offset: i64,
    pub(super) value: Value,
}

/// One piece under a write: where it starts in the slot, and its type.
#[derive(Clone, Copy)]
pub(super) struct Piece {
    pub(super) offset: i64,
    pub(super) ty: Type,
}

/// What the pass cut and joined so far.
#[derive(Default)]
pub(super) struct Slices {
    /// A value cut out of a wider integer: that integer and the first bit taken.
    cuts: BTreeMap<Value, (Value, u32)>,
    /// A value joined from whole integers: each with the bit it starts at, in ascending order, covering every bit.
    joins: BTreeMap<Value, Vec<(u32, Value)>>,
}

impl Slices {
    /// The whole integers a value was joined from, each with the bit it starts at.
    pub(super) fn parts(&self, value: Value) -> Option<&[(u32, Value)]> {
        self.joins.get(&value).map(Vec::as_slice)
    }

    /// Says that `value` holds exactly these integers, each at its bit, covering every bit: a wide load the pass
    /// also made in parts.
    pub(super) fn joined_from(&mut self, value: Value, parts: Vec<(u32, Value)>) {
        self.joins.insert(value, parts);
    }

    /// Bits `from..from + ty.bits()` of an integer, as `ty`.
    pub(super) fn cut(&mut self, cursor: &mut FuncCursor<'_>, value: Value, from: u32, ty: Type) -> Value {
        let whole = cursor.func.dfg.value_type(value);
        if whole == ty {
            return value;
        }
        let until = from + ty.bits();
        let inside: Vec<(u32, Value)> = self
            .parts(value)
            .unwrap_or_default()
            .iter()
            .copied()
            .filter(|&(at, part)| at < until && at + cursor.func.dfg.value_type(part).bits() > from)
            .collect();
        let covered =
            inside.iter().all(|&(at, part)| at >= from && at + cursor.func.dfg.value_type(part).bits() <= until);
        match inside.as_slice() {
            // Inside one part: cut from that part, which is narrower, so this ends within three steps.
            &[(at, part)] if !covered => return self.cut(cursor, part, from - at, ty),
            // Exactly some parts: those, joined.
            parts if !parts.is_empty() && covered => {
                let moved: Vec<(u32, Value)> = parts.iter().map(|&(at, part)| (at - from, part)).collect();
                return self.join(cursor, ty, &moved);
            }
            _ => {}
        }
        let shifted = if from == 0 {
            value
        } else {
            cursor.ins().ushr_imm_u(value, i64::from(from))
        };
        let taken = cursor.ins().ireduce(ty, shifted);
        self.cuts.insert(taken, (value, from));
        taken
    }

    /// The integer `ty` that holds each part at its bit and zero elsewhere. The parts are whole integers that do
    /// not overlap, in ascending order.
    pub(super) fn join(&mut self, cursor: &mut FuncCursor<'_>, ty: Type, parts: &[(u32, Value)]) -> Value {
        if let Some(whole) = self.cut_from_one(cursor, ty, parts) {
            return whole;
        }
        let mut placed = Vec::with_capacity(parts.len());
        let mut bits = 0;
        for &(at, part) in parts {
            let part_type = cursor.func.dfg.value_type(part);
            bits += part_type.bits();
            let wide = if part_type == ty {
                part
            } else {
                cursor.ins().uextend(ty, part)
            };
            let moved = if at == 0 {
                wide
            } else {
                cursor.ins().ishl_imm_u(wide, i64::from(at))
            };
            placed.push(moved);
        }
        let Some((&first, rest)) = placed.split_first() else {
            return cursor.ins().iconst(ty, 0);
        };
        let mut joined = first;
        for &more in rest {
            joined = cursor.ins().bor(joined, more);
        }
        let complete = bits == ty.bits();
        let several = parts.len() > 1;
        if complete && several {
            self.joins.insert(joined, parts.to_vec());
        }
        joined
    }

    /// The value every part was cut from, when they are all of one value of type `ty`, each at the bit it was cut
    /// at.
    fn cut_from_one(&self, cursor: &FuncCursor<'_>, ty: Type, parts: &[(u32, Value)]) -> Option<Value> {
        let &(_, first) = parts.first()?;
        let &(whole, _) = self.cuts.get(&first)?;
        let mut bits = 0;
        for &(at, part) in parts {
            let &(origin, from) = self.cuts.get(&part)?;
            let in_place = origin == whole && from == at;
            if !in_place {
                return None;
            }
            bits += cursor.func.dfg.value_type(part).bits();
        }
        let all = bits == ty.bits() && cursor.func.dfg.value_type(whole) == ty;
        all.then_some(whole)
    }

    /// Bytes `offset..offset + ty.bytes()` of a slot as the integer `ty`, from the pieces that overlap them. A byte
    /// no piece holds reads zero.
    pub(super) fn read(&mut self, cursor: &mut FuncCursor<'_>, held: &[Held], offset: i64, ty: Type) -> Value {
        let end = offset + i64::from(ty.bytes());
        let mut inside = Vec::new();
        let mut across = Vec::new();
        for piece in held {
            let piece_bytes = cursor.func.dfg.value_type(piece.value).bytes();
            let piece_end = piece.offset + i64::from(piece_bytes);
            let apart = piece_end <= offset || piece.offset >= end;
            if apart {
                continue;
            }
            let value = integer(cursor, piece.value);
            let contains = piece.offset <= offset && piece_end >= end;
            if contains {
                return self.cut(cursor, value, bits(offset - piece.offset), ty);
            }
            let within = piece.offset >= offset && piece_end <= end;
            if within {
                inside.push((bits(piece.offset - offset), value));
                continue;
            }
            // The piece sticks out on one side: its bytes inside the range, moved to where the range has them.
            let placed = if piece.offset < offset {
                let shifted = cursor.ins().ushr_imm_u(value, i64::from(bits(offset - piece.offset)));
                resized(cursor, ty, shifted)
            } else {
                let sized = resized(cursor, ty, value);
                cursor.ins().ishl_imm_u(sized, i64::from(bits(piece.offset - offset)))
            };
            across.push(placed);
        }
        let mut terms = Vec::with_capacity(1 + across.len());
        let whole_pieces = !inside.is_empty() || across.is_empty();
        if whole_pieces {
            terms.push(self.join(cursor, ty, &inside));
        }
        terms.extend(across);
        let mut read = terms[0];
        for &more in &terms[1..] {
            read = cursor.ins().bor(read, more);
        }
        read
    }

    /// What each of the pieces under a write holds once the integer `value` is written at byte `offset` of the
    /// slot, in the piece's own type. Every piece overlaps the bytes written; `old` gives the value a piece holds now,
    /// and is asked only for a piece the write covers in part.
    pub(super) fn write(
        &mut self,
        cursor: &mut FuncCursor<'_>,
        under: &[Piece],
        offset: i64,
        value: Value,
        old: impl Fn(usize) -> Value,
    ) -> Vec<Value> {
        let ty = cursor.func.dfg.value_type(value);
        let end = offset + i64::from(ty.bytes());
        let mut written = Vec::with_capacity(under.len());
        for (position, piece) in under.iter().enumerate() {
            let whole = piece.ty.as_int();
            let piece_end = piece.offset + i64::from(piece.ty.bytes());
            let covered = piece.offset >= offset && piece_end <= end;
            let new = if covered {
                self.cut(cursor, value, bits(piece.offset - offset), whole)
            } else {
                // Only some bytes of the piece are written: the others keep what they hold.
                let held = integer(cursor, old(position));
                let low = piece.offset.max(offset);
                let high = piece_end.min(end);
                let taken = if low > offset {
                    cursor.ins().ushr_imm_u(value, i64::from(bits(low - offset)))
                } else {
                    value
                };
                let sized = resized(cursor, whole, taken);
                let placed = if low > piece.offset {
                    cursor.ins().ishl_imm_u(sized, i64::from(bits(low - piece.offset)))
                } else {
                    sized
                };
                let mask = ((1u64 << bits(high - low)) - 1) << bits(low - piece.offset);
                let kept = cursor.ins().band_imm_s(held, !mask as i64);
                cursor.ins().bor(kept, placed)
            };
            written.push(cast(cursor, piece.ty, new));
        }
        written
    }
}

/// The value as an integer of its size: itself, or its bits.
pub(super) fn integer(cursor: &mut FuncCursor<'_>, value: Value) -> Value {
    let ty = cursor.func.dfg.value_type(value);
    cast(cursor, ty.as_int(), value)
}

/// An integer as another integer type: its low bits, or itself with zeros above.
fn resized(cursor: &mut FuncCursor<'_>, ty: Type, value: Value) -> Value {
    let from = cursor.func.dfg.value_type(value);
    if from.bits() > ty.bits() {
        cursor.ins().ireduce(ty, value)
    } else if from.bits() < ty.bits() {
        cursor.ins().uextend(ty, value)
    } else {
        value
    }
}

/// A count of bytes inside one integer, as bits.
fn bits(bytes: i64) -> u32 {
    u32::try_from(bytes * 8).expect("a distance inside an integer of at most eight bytes")
}
