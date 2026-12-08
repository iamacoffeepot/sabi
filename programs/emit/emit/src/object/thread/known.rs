//! What is known of an integer value on one edge: the range of its bits, read unsigned.
//!
//! The walk of `path.rs` asks this of every value a block computes from what an edge passed it, and a branch is
//! decided when the range of its condition is zero alone or holds no zero. Only what is true whichever way the
//! value was reached is said of a value the edge did not pass: its own instruction, read a few operands deep.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{Function, Inst, InstructionData, Opcode, Type, Value, ValueDef};
use std::collections::BTreeMap;

/// How many instructions deep an operand is read.
pub(super) const DEPTH: u8 = 4;

/// Every value an integer can have: the least and the greatest of its bits read unsigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Span {
    pub(super) least: u64,
    pub(super) most: u64,
}

impl Span {
    const fn exactly(value: u64) -> Self {
        Self { least: value, most: value }
    }

    const fn is_exact(self) -> bool {
        self.least == self.most
    }

    /// Whether the span holds fewer values than its type has: something is known.
    pub(super) fn is_narrower_than(self, ty: Type) -> bool {
        mask(ty).is_some_and(|all| self.most - self.least < all)
    }

    const fn around(self, other: Self) -> Self {
        let least = if self.least < other.least {
            self.least
        } else {
            other.least
        };
        let most = if self.most > other.most {
            self.most
        } else {
            other.most
        };
        Self { least, most }
    }
}

/// What a comparison of two spans comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Holds,
    Fails,
    Open,
}

impl Verdict {
    const fn of(holds: bool, fails: bool) -> Self {
        match (holds, fails) {
            (true, _) => Self::Holds,
            (false, true) => Self::Fails,
            (false, false) => Self::Open,
        }
    }

    const fn inverted(self) -> Self {
        match self {
            Self::Holds => Self::Fails,
            Self::Fails => Self::Holds,
            Self::Open => Self::Open,
        }
    }
}

/// The spans of the values the edge decided, by value: the parameters of the blocks it goes through and what
/// those blocks compute from them.
pub(super) type Decided = BTreeMap<Value, Span>;

/// Every bit of an integer type of at most 64 bits; `None` for any other type, of which nothing is said.
fn mask(ty: Type) -> Option<u64> {
    let counted = ty.is_int() && ty.bits() <= u64::BITS;
    counted.then(|| u64::MAX >> (u64::BITS - ty.bits()))
}

/// What is known of `value`: what the edge decided, else what its own instruction says. `None` for a value that
/// is not an integer of at most 64 bits.
pub(super) fn of(func: &Function, decided: &Decided, value: Value) -> Option<Span> {
    of_at(func, decided, value, DEPTH)
}

fn of_at(func: &Function, decided: &Decided, value: Value, depth: u8) -> Option<Span> {
    let value = func.dfg.resolve_aliases(value);
    if let Some(&span) = decided.get(&value) {
        return Some(span);
    }

    let whole = Span { least: 0, most: mask(func.dfg.value_type(value))? };
    if depth == 0 {
        return Some(whole);
    }
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return Some(whole);
    };
    let read = of_inst(func, decided, inst, depth - 1);
    Some(read.unwrap_or(whole))
}

/// What the first result of `inst` is, from what is known of its operands; `None` when the instruction is not
/// one this reads or says nothing.
pub(super) fn of_inst(func: &Function, decided: &Decided, inst: Inst, depth: u8) -> Option<Span> {
    let bits = mask(func.dfg.value_type(func.dfg.first_result(inst)))?;
    let known = |value: Value| of_at(func, decided, value, depth);

    let span = match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Span::exactly(imm.bits().cast_unsigned() & bits),
        InstructionData::Unary { opcode: Opcode::Uextend, arg } => known(arg)?,
        InstructionData::Unary { opcode: Opcode::Ireduce, arg } => {
            let wide = known(arg)?;
            if wide.most > bits {
                return None;
            }
            wide
        }
        InstructionData::Binary { opcode: Opcode::Band, args: [first, second] } => {
            let (first, second) = (known(first)?, known(second)?);
            let both_exact = first.is_exact() && second.is_exact();
            if both_exact {
                Span::exactly(first.least & second.least)
            } else {
                Span { least: 0, most: first.most.min(second.most) }
            }
        }
        InstructionData::Binary { opcode, args: [first, second] } => {
            let (first, second) = (known(first)?, known(second)?);
            let both_exact = first.is_exact() && second.is_exact();
            if !both_exact {
                return None;
            }
            let value = match opcode {
                Opcode::Iadd => first.least.wrapping_add(second.least),
                Opcode::Isub => first.least.wrapping_sub(second.least),
                Opcode::Imul => first.least.wrapping_mul(second.least),
                Opcode::Bor => first.least | second.least,
                Opcode::Bxor => first.least ^ second.least,
                _ => return None,
            };
            Span::exactly(value & bits)
        }
        InstructionData::IntCompare { cond, args: [first, second], .. } => {
            let all = mask(func.dfg.value_type(first))?;
            match compare(cond, all, known(first)?, known(second)?) {
                Verdict::Holds => Span::exactly(1),
                Verdict::Fails => Span::exactly(0),
                Verdict::Open => Span { least: 0, most: 1 },
            }
        }
        InstructionData::Ternary { opcode: Opcode::Select, args: [condition, then, otherwise] } => {
            let condition = known(condition)?;
            if condition.least > 0 {
                known(then)?
            } else if condition.most == 0 {
                known(otherwise)?
            } else {
                known(then)?.around(known(otherwise)?)
            }
        }
        _ => return None,
    };
    Some(span)
}

/// Whether `first cond second` holds for every pair of values in the two spans, fails for every pair, or neither.
/// `all` is every bit of the compared type.
fn compare(cond: IntCC, all: u64, first: Span, second: Span) -> Verdict {
    let apart = first.most < second.least || second.most < first.least;
    let one_value = first.is_exact() && second.is_exact() && first.least == second.least;
    let below = Verdict::of(first.most < second.least, first.least >= second.most);
    let not_above = Verdict::of(first.most <= second.least, first.least > second.most);
    let above = Verdict::of(first.least > second.most, first.most <= second.least);
    let not_below = Verdict::of(first.least >= second.most, first.most < second.least);

    // Read signed, two spans that both lie below the sign bit order as they do unsigned.
    let sign = all ^ (all >> 1);
    let unsigned_order = first.most < sign && second.most < sign;
    let signed = |verdict: Verdict| {
        if unsigned_order {
            verdict
        } else {
            Verdict::Open
        }
    };

    match cond {
        IntCC::Equal => Verdict::of(one_value, apart),
        IntCC::NotEqual => Verdict::of(one_value, apart).inverted(),
        IntCC::UnsignedLessThan => below,
        IntCC::UnsignedLessThanOrEqual => not_above,
        IntCC::UnsignedGreaterThan => above,
        IntCC::UnsignedGreaterThanOrEqual => not_below,
        IntCC::SignedLessThan => signed(below),
        IntCC::SignedLessThanOrEqual => signed(not_above),
        IntCC::SignedGreaterThan => signed(above),
        IntCC::SignedGreaterThanOrEqual => signed(not_below),
    }
}
