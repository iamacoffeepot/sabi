//! Facts a taken branch implies: which way its condition went, and what that says about the values it compared.
//!
//! `while i < len { xs[i] }` tests `i < len` twice, once for the loop and once for the index. The second test is the
//! same comparison of the same two values, in a block the first test's taken edge dominates, so its answer is known.
//! The mid-end merges the two `icmp` into one value but keeps both branches on it; this module is what tells the
//! fold that the value is non-zero past the first branch.
//!
//! A fact is taken only from a branch edge that dominates the block it is used in: the block has that edge as its
//! one way in. On every path to a block the edge dominates, the branch ran after the last definition of the values
//! it tested (each of them dominates the branch), so the fact is about the values the block sees.

use super::known::{Known, Range, signed_max};
use cranelift_codegen::ir::condcodes::{CondCode, IntCC};
use cranelift_codegen::ir::{Function, InstructionData, Opcode, Value, ValueDef};

const LESS: u8 = 1;
const EQUAL: u8 = 2;
const GREATER: u8 = 4;
const EVERY: u8 = LESS | EQUAL | GREATER;

/// How deep a fact is followed into the values a condition was computed from.
const DEPTH: u8 = 4;

/// The orders two values may be in: as unsigned numbers and as signed numbers. Each is a set of `LESS`, `EQUAL`,
/// `GREATER`. The empty set means the point is unreachable; nothing is folded from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Relation {
    unsigned: u8,
    signed: u8,
}

impl Relation {
    /// Nothing is known.
    pub(super) const ANY: Self = Self { unsigned: EVERY, signed: EVERY };

    /// A value against itself.
    pub(super) const SAME: Self = Self { unsigned: EQUAL, signed: EQUAL };

    /// The orders in which `icmp cond first, second` is true.
    pub(super) fn of(cond: IntCC) -> Self {
        let (unsigned, signed) = match cond {
            IntCC::Equal => (EQUAL, EQUAL),
            IntCC::NotEqual => (LESS | GREATER, LESS | GREATER),
            IntCC::UnsignedLessThan => (LESS, EVERY),
            IntCC::UnsignedLessThanOrEqual => (LESS | EQUAL, EVERY),
            IntCC::UnsignedGreaterThan => (GREATER, EVERY),
            IntCC::UnsignedGreaterThanOrEqual => (GREATER | EQUAL, EVERY),
            IntCC::SignedLessThan => (EVERY, LESS),
            IntCC::SignedLessThanOrEqual => (EVERY, LESS | EQUAL),
            IntCC::SignedGreaterThan => (EVERY, GREATER),
            IntCC::SignedGreaterThanOrEqual => (EVERY, GREATER | EQUAL),
        };
        Self { unsigned, signed }.settled()
    }

    /// The same orders read as `second` against `first`.
    pub(super) fn reversed(self) -> Self {
        Self { unsigned: reversed(self.unsigned), signed: reversed(self.signed) }
    }

    /// The orders both relations allow.
    pub(super) fn both(self, other: Self) -> Self {
        Self { unsigned: self.unsigned & other.unsigned, signed: self.signed & other.signed }.settled()
    }

    /// Whether `icmp cond first, second` is the same in every order this relation allows, and what it is.
    pub(super) fn decides(self, cond: IntCC) -> Option<bool> {
        let (orders, holds_in) = match cond {
            IntCC::Equal => (self.unsigned, EQUAL),
            IntCC::NotEqual => (self.unsigned, LESS | GREATER),
            IntCC::UnsignedLessThan => (self.unsigned, LESS),
            IntCC::UnsignedLessThanOrEqual => (self.unsigned, LESS | EQUAL),
            IntCC::UnsignedGreaterThan => (self.unsigned, GREATER),
            IntCC::UnsignedGreaterThanOrEqual => (self.unsigned, GREATER | EQUAL),
            IntCC::SignedLessThan => (self.signed, LESS),
            IntCC::SignedLessThanOrEqual => (self.signed, LESS | EQUAL),
            IntCC::SignedGreaterThan => (self.signed, GREATER),
            IntCC::SignedGreaterThanOrEqual => (self.signed, GREATER | EQUAL),
        };
        let unreachable = self.unsigned == 0 || self.signed == 0;
        if unreachable {
            return None;
        }
        let always = orders & !holds_in == 0;
        let never = orders & holds_in == 0;
        match (always, never) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => None,
        }
    }

    /// Two values are equal as unsigned numbers exactly when they are equal as signed numbers: what one order rules
    /// out or leaves as the only case about equality, the other does too.
    fn settled(self) -> Self {
        let Self { mut unsigned, mut signed } = self;
        let may_be_equal = unsigned & EQUAL != 0 && signed & EQUAL != 0;
        if !may_be_equal {
            unsigned &= !EQUAL;
            signed &= !EQUAL;
        }
        let must_be_equal = unsigned == EQUAL || signed == EQUAL;
        if must_be_equal {
            unsigned &= EQUAL;
            signed &= EQUAL;
        }
        Self { unsigned, signed }
    }
}

fn reversed(orders: u8) -> u8 {
    let less = orders & LESS != 0;
    let greater = orders & GREATER != 0;
    (orders & EQUAL)
        | (if greater {
            LESS
        } else {
            0
        })
        | (if less {
            GREATER
        } else {
            0
        })
}

/// Records that `condition` was non-zero (`holds`) or zero where a branch or a conditional trap tested it.
pub(super) fn assume(func: &Function, known: &mut Known, condition: Value, holds: bool) {
    assume_truth(func, known, condition, holds, DEPTH);
}

/// Records that `remainder`, the result of an unsigned remainder by `divisor` that did not trap, is below it.
pub(super) fn assume_remainder(known: &mut Known, remainder: Value, divisor: Value) {
    known.restrict(remainder, divisor, Relation::of(IntCC::UnsignedLessThan));
}

fn assume_truth(func: &Function, known: &mut Known, condition: Value, holds: bool, depth: u8) {
    let condition = func.dfg.resolve_aliases(condition);
    let Some((lowest, highest)) = known.range(func, condition) else {
        return;
    };
    let wanted = if holds {
        (lowest.max(1), highest)
    } else {
        (0, 0)
    };
    let reachable = wanted.0 <= wanted.1 && lowest <= wanted.1;
    if !reachable {
        return;
    }
    known.set_range(condition, wanted);
    if depth == 0 {
        return;
    }

    let ValueDef::Result(inst, 0) = func.dfg.value_def(condition) else {
        return;
    };
    match func.dfg.insts[inst] {
        InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args } => {
            let cond = if holds {
                cond
            } else {
                cond.complement()
            };
            assume_comparison(func, known, cond, args[0], args[1], depth - 1);
        }
        // A zero-extended value is zero exactly when the value is.
        InstructionData::Unary { opcode: Opcode::Uextend, arg } => assume_truth(func, known, arg, holds, depth - 1),
        // `a & b` is non-zero only if both are; `a | b` is zero only if both are.
        InstructionData::Binary { opcode: Opcode::Band, args } if holds => {
            assume_truth(func, known, args[0], true, depth - 1);
            assume_truth(func, known, args[1], true, depth - 1);
        }
        InstructionData::Binary { opcode: Opcode::Bor, args } if !holds => {
            assume_truth(func, known, args[0], false, depth - 1);
            assume_truth(func, known, args[1], false, depth - 1);
        }
        // `a ^ b` is zero exactly when the two are equal.
        InstructionData::Binary { opcode: Opcode::Bxor, args } => {
            let cond = if holds {
                IntCC::NotEqual
            } else {
                IntCC::Equal
            };
            assume_comparison(func, known, cond, args[0], args[1], depth - 1);
        }
        _ => {}
    }
}

/// Records that `icmp cond first, second` is true.
fn assume_comparison(func: &Function, known: &mut Known, cond: IntCC, first: Value, second: Value, depth: u8) {
    let first = func.dfg.resolve_aliases(first);
    let second = func.dfg.resolve_aliases(second);
    let (Some(first_range), Some(second_range)) = (known.range(func, first), known.range(func, second)) else {
        return;
    };
    let Some(signed_max) = signed_max(func.dfg.value_type(first)) else {
        return;
    };
    known.restrict(first, second, Relation::of(cond));

    match cond {
        IntCC::Equal => {
            let shared = (first_range.0.max(second_range.0), first_range.1.min(second_range.1));
            narrow(func, known, first, shared, depth);
            narrow(func, known, second, shared, depth);
        }
        IntCC::NotEqual => {
            narrow(func, known, first, without(first_range, second_range), depth);
            narrow(func, known, second, without(second_range, first_range), depth);
        }
        IntCC::UnsignedLessThan => ordered(func, known, first, second, 1, depth),
        IntCC::UnsignedLessThanOrEqual => ordered(func, known, first, second, 0, depth),
        IntCC::UnsignedGreaterThan => ordered(func, known, second, first, 1, depth),
        IntCC::UnsignedGreaterThanOrEqual => ordered(func, known, second, first, 0, depth),
        IntCC::SignedLessThan => signed_ordered(func, known, first, second, 1, signed_max, depth),
        IntCC::SignedLessThanOrEqual => signed_ordered(func, known, first, second, 0, signed_max, depth),
        IntCC::SignedGreaterThan => signed_ordered(func, known, second, first, 1, signed_max, depth),
        IntCC::SignedGreaterThanOrEqual => signed_ordered(func, known, second, first, 0, signed_max, depth),
    }
}

/// `range` without the one value of `other`, when `other` is one value at an end of `range`.
fn without(range: Range, other: Range) -> Range {
    let single = other.0 == other.1;
    let (lowest, highest) = range;
    match (single, other.0 == lowest, other.0 == highest) {
        // The one value both could be is ruled out: unreachable, which `narrow` drops.
        (true, true, true) => (1, 0),
        (true, true, false) => (lowest + 1, highest),
        (true, false, true) => (lowest, highest - 1),
        _ => range,
    }
}

/// Records `smaller + gap <= larger` as unsigned numbers, `gap` being 0 or 1.
fn ordered(func: &Function, known: &mut Known, smaller: Value, larger: Value, gap: u64, depth: u8) {
    let (Some(smaller_range), Some(larger_range)) = (known.range(func, smaller), known.range(func, larger)) else {
        return;
    };
    let (Some(highest), Some(lowest)) = (larger_range.1.checked_sub(gap), smaller_range.0.checked_add(gap)) else {
        return;
    };
    narrow(func, known, smaller, (smaller_range.0, smaller_range.1.min(highest)), depth);
    narrow(func, known, larger, (larger_range.0.max(lowest), larger_range.1), depth);
}

/// Records `smaller + gap <= larger` as signed numbers. It says something about unsigned ranges only when the
/// smaller side is known not to be negative: then the larger side is not negative either, and the two are in the
/// same order as unsigned numbers.
fn signed_ordered(
    func: &Function,
    known: &mut Known,
    smaller: Value,
    larger: Value,
    gap: u64,
    signed_max: u64,
    depth: u8,
) {
    let (Some(smaller_range), Some(larger_range)) = (known.range(func, smaller), known.range(func, larger)) else {
        return;
    };
    let smaller_not_negative = smaller_range.1 <= signed_max;
    if !smaller_not_negative {
        return;
    }
    narrow(func, known, larger, (larger_range.0, larger_range.1.min(signed_max)), depth);
    ordered(func, known, smaller, larger, gap, depth);
}

/// Cuts the range of `value` down to `range`. A cut that leaves nothing means the point is unreachable, and is
/// dropped. A cut that newly settles whether the value is zero is followed into what the value was computed from.
fn narrow(func: &Function, known: &mut Known, value: Value, range: Range, depth: u8) {
    let Some(before) = known.range(func, value) else {
        return;
    };
    let after = (before.0.max(range.0), before.1.min(range.1));
    let reachable = after.0 <= after.1;
    if !reachable || after == before {
        return;
    }
    known.set_range(value, after);
    if depth == 0 {
        return;
    }

    let newly_zero = after.1 == 0 && before.1 != 0;
    let newly_non_zero = after.0 != 0 && before.0 == 0;
    if newly_zero {
        assume_truth(func, known, value, false, depth - 1);
    } else if newly_non_zero {
        assume_truth(func, known, value, true, depth - 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unsigned_order_decides_the_comparisons_it_implies_and_no_signed_one() {
        let less = Relation::of(IntCC::UnsignedLessThan);

        assert_eq!(less.decides(IntCC::UnsignedLessThan), Some(true));
        assert_eq!(less.decides(IntCC::UnsignedLessThanOrEqual), Some(true));
        assert_eq!(less.decides(IntCC::UnsignedGreaterThanOrEqual), Some(false));
        assert_eq!(less.decides(IntCC::UnsignedGreaterThan), Some(false));
        assert_eq!(less.decides(IntCC::Equal), Some(false));
        assert_eq!(less.decides(IntCC::NotEqual), Some(true));
        assert_eq!(less.decides(IntCC::SignedLessThan), None);
        assert_eq!(less.decides(IntCC::SignedGreaterThanOrEqual), None);
    }

    #[test]
    fn at_most_leaves_strictly_less_and_equal_open() {
        let at_most = Relation::of(IntCC::UnsignedLessThanOrEqual);

        assert_eq!(at_most.decides(IntCC::UnsignedLessThan), None);
        assert_eq!(at_most.decides(IntCC::Equal), None);
        assert_eq!(at_most.decides(IntCC::UnsignedGreaterThan), Some(false));
    }

    #[test]
    fn reading_a_relation_the_other_way_round_swaps_less_and_greater() {
        let greater = Relation::of(IntCC::UnsignedLessThan).reversed();

        assert_eq!(greater.decides(IntCC::UnsignedGreaterThan), Some(true));
        assert_eq!(greater.decides(IntCC::UnsignedLessThan), Some(false));
    }

    #[test]
    fn at_most_and_not_equal_together_are_strictly_less() {
        let both = Relation::of(IntCC::UnsignedLessThanOrEqual).both(Relation::of(IntCC::NotEqual));

        assert_eq!(both.decides(IntCC::UnsignedLessThan), Some(true));
    }

    #[test]
    fn two_facts_that_cannot_both_hold_decide_nothing() {
        let neither = Relation::of(IntCC::UnsignedLessThan).both(Relation::of(IntCC::UnsignedGreaterThan));

        assert_eq!(neither.decides(IntCC::UnsignedLessThan), None);
        assert_eq!(neither.decides(IntCC::Equal), None);
    }
}
