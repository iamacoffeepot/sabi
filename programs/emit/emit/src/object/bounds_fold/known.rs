//! What the fold knows at the point it has reached: unsigned ranges of values and orders between pairs of values.
//!
//! Facts are scoped by the dominator tree. The walk takes a mark when it enters a block and rolls back to it when it
//! has finished the blocks that block dominates, so a fact learned from a branch never reaches a block the branch
//! does not dominate.

use super::implied::Relation;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{Function, Type, Value, types};
use std::collections::BTreeMap;

/// An inclusive unsigned range `(lowest, highest)`.
pub(super) type Range = (u64, u64);

/// The range that says nothing, before it is cut to a type's width.
const ANY: Range = (0, u64::MAX);

enum Undo {
    Range(Value, Range),
    Relation((Value, Value), Relation),
}

pub(super) struct Known {
    /// Per value, the range it is known to lie in. `ANY` where nothing is known.
    ranges: SecondaryMap<Value, Range>,
    /// Per pair `(lower index, higher index)`, the orders the two values may be in. Absent where any order may hold.
    relations: BTreeMap<(Value, Value), Relation>,
    undo: Vec<Undo>,
}

impl Known {
    pub(super) fn new() -> Self {
        Self { ranges: SecondaryMap::with_default(ANY), relations: BTreeMap::new(), undo: Vec::new() }
    }

    /// The point to roll back to when the facts learned from here on stop holding.
    pub(super) fn mark(&self) -> usize {
        self.undo.len()
    }

    pub(super) fn rollback(&mut self, mark: usize) {
        while self.undo.len() > mark {
            match self.undo.pop() {
                Some(Undo::Range(value, range)) => self.ranges[value] = range,
                Some(Undo::Relation(pair, Relation::ANY)) => {
                    self.relations.remove(&pair);
                }
                Some(Undo::Relation(pair, relation)) => {
                    self.relations.insert(pair, relation);
                }
                None => {}
            }
        }
    }

    /// The range of an integer value of at most 64 bits; `None` for a value of any other type.
    pub(super) fn range(&self, func: &Function, value: Value) -> Option<Range> {
        let value = func.dfg.resolve_aliases(value);
        let mask = int_mask(func.dfg.value_type(value))?;
        let (lowest, highest) = self.ranges[value];
        Some((lowest.min(mask), highest.min(mask)))
    }

    pub(super) fn set_range(&mut self, value: Value, range: Range) {
        let before = self.ranges[value];
        if before != range {
            self.undo.push(Undo::Range(value, before));
            self.ranges[value] = range;
        }
    }

    /// The orders `first` and `second` may be in, read as `first` against `second`.
    pub(super) fn relation(&self, first: Value, second: Value) -> Relation {
        if first == second {
            return Relation::SAME;
        }
        if first < second {
            self.relations.get(&(first, second)).copied().unwrap_or(Relation::ANY)
        } else {
            self.relations.get(&(second, first)).copied().unwrap_or(Relation::ANY).reversed()
        }
    }

    /// Records that `first` against `second` is in one of the orders of `relation`, on top of what is known.
    pub(super) fn restrict(&mut self, first: Value, second: Value, relation: Relation) {
        if first == second {
            return;
        }
        let (pair, relation) = if first < second {
            ((first, second), relation)
        } else {
            ((second, first), relation.reversed())
        };
        let before = self.relations.get(&pair).copied().unwrap_or(Relation::ANY);
        let after = before.both(relation);
        if after != before {
            self.undo.push(Undo::Relation(pair, before));
            self.relations.insert(pair, after);
        }
    }
}

pub(super) fn int_mask(ty: Type) -> Option<u64> {
    match ty {
        types::I8 => Some(u64::from(u8::MAX)),
        types::I16 => Some(u64::from(u16::MAX)),
        types::I32 => Some(u64::from(u32::MAX)),
        types::I64 => Some(u64::MAX),
        _ => None,
    }
}

pub(super) fn signed_max(ty: Type) -> Option<u64> {
    match ty {
        types::I8 => Some(i8::MAX as u64),
        types::I16 => Some(i16::MAX as u64),
        types::I32 => Some(i32::MAX as u64),
        types::I64 => Some(i64::MAX as u64),
        _ => None,
    }
}
