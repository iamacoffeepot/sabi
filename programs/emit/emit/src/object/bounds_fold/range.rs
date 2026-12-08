//! Unsigned ranges of instruction results and what they decide about a comparison.

use super::known::{Known, Range, int_mask, signed_max};
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{Function, Inst, InstructionData, Opcode, Type, Value};

/// The range of the one result of `inst`, from the ranges of its arguments; `None` when it has no single integer
/// result of at most 64 bits.
pub(super) fn infer_inst_range(func: &Function, inst: Inst, known: &Known) -> Option<(Value, Range)> {
    let results = func.dfg.inst_results(inst);
    if results.len() != 1 {
        return None;
    }
    let result = results[0];
    let ty = func.dfg.value_type(result);
    let mask = int_mask(ty)?;

    let range = match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => {
            let c = imm.bits().cast_unsigned() & mask;
            (c, c)
        }
        InstructionData::Load { opcode: Opcode::Uload8, .. } => (0, 255u64.min(mask)),
        InstructionData::Load { opcode: Opcode::Uload16, .. } => (0, 65_535u64.min(mask)),
        InstructionData::Load { opcode: Opcode::Uload32, .. } => (0, u64::from(u32::MAX).min(mask)),
        InstructionData::Unary { opcode: Opcode::Uextend, arg } => {
            let src_mask = int_mask(func.dfg.value_type(arg))?;
            let (lo, hi) = known.range(func, arg).unwrap_or((0, src_mask));
            (lo.min(src_mask), hi.min(src_mask))
        }
        InstructionData::Unary { opcode: Opcode::Ireduce, arg } => {
            let (lo, hi) = known.range(func, arg)?;
            if hi <= mask {
                (lo, hi)
            } else {
                (0, mask)
            }
        }
        InstructionData::Binary { opcode: Opcode::Band, args } => {
            let (la, ha) = known.range(func, args[0])?;
            let (lb, hb) = known.range(func, args[1])?;
            if la == ha && lb == hb {
                let c = (la & lb) & mask;
                (c, c)
            } else {
                (0, ha.min(hb) & mask)
            }
        }
        InstructionData::Binary { opcode: Opcode::Bor, args } => {
            let (la, ha) = known.range(func, args[0])?;
            let (lb, hb) = known.range(func, args[1])?;
            if la == ha && lb == hb {
                let c = (la | lb) & mask;
                (c, c)
            } else {
                let hi = (pow2_mask(ha) | pow2_mask(hb)) & mask;
                (la.max(lb), hi)
            }
        }
        InstructionData::Binary { opcode: Opcode::Bxor, args } => {
            let (la, ha) = known.range(func, args[0])?;
            let (lb, hb) = known.range(func, args[1])?;
            if la == ha && lb == hb {
                let c = (la ^ lb) & mask;
                (c, c)
            } else {
                let hi = (pow2_mask(ha) | pow2_mask(hb)) & mask;
                (0, hi)
            }
        }
        InstructionData::Binary { opcode: Opcode::Ushr, args } => {
            let (la, ha) = known.range(func, args[0])?;
            let (lb, hb) = known.range(func, args[1])?;
            if lb == hb {
                let shift = (lb & u64::from(ty.bits() - 1)) as u32;
                (la >> shift, ha >> shift)
            } else {
                (0, ha)
            }
        }
        InstructionData::Binary { opcode: Opcode::Ishl, args } => {
            let (la, ha) = known.range(func, args[0])?;
            let (lb, hb) = known.range(func, args[1])?;
            if lb == hb {
                let shift = (lb & u64::from(ty.bits() - 1)) as u32;
                if ha <= (mask >> shift) {
                    (la << shift, ha << shift)
                } else {
                    (0, mask)
                }
            } else {
                (0, mask)
            }
        }
        InstructionData::Binary { opcode: Opcode::Udiv, args } => {
            let (la, ha) = known.range(func, args[0])?;
            let (lb, hb) = known.range(func, args[1])?;
            if lb == hb && lb > 0 {
                (la / lb, ha / lb)
            } else {
                (0, ha)
            }
        }
        InstructionData::Binary { opcode: Opcode::Urem, args } => {
            let (_, ha) = known.range(func, args[0])?;
            let (lb, hb) = known.range(func, args[1])?;
            if lb == hb && lb > 0 {
                (0, ha.min(lb - 1))
            } else {
                (0, ha)
            }
        }
        InstructionData::Binary { opcode: Opcode::Iadd, args } => {
            let (la, ha) = known.range(func, args[0])?;
            let (lb, hb) = known.range(func, args[1])?;
            if ha.checked_add(hb).is_some_and(|hi| hi <= mask) {
                (la + lb, ha + hb)
            } else {
                (0, mask)
            }
        }
        InstructionData::Binary { opcode: Opcode::Isub, args } => {
            let (la, ha) = known.range(func, args[0])?;
            let (lb, hb) = known.range(func, args[1])?;
            if la >= hb {
                (la - hb, ha - lb)
            } else {
                (0, mask)
            }
        }
        InstructionData::Ternary { opcode: Opcode::Select, args } => {
            let (la, ha) = known.range(func, args[1])?;
            let (lb, hb) = known.range(func, args[2])?;
            (la.min(lb), ha.max(hb))
        }
        _ => (0, mask),
    };

    Some((result, range))
}

fn pow2_mask(value: u64) -> u64 {
    if value == 0 {
        0
    } else {
        u64::MAX >> value.leading_zeros()
    }
}

/// Whether `icmp cond` of two values in these ranges is the same for every pair of values in them, and what it is.
pub(super) fn eval_icmp(cond: IntCC, ty: Type, lhs: Option<Range>, rhs: Option<Range>) -> Option<bool> {
    let (la, ha) = lhs?;
    let (lb, hb) = rhs?;
    let smax = signed_max(ty)?;
    let both_non_negative = ha <= smax && hb <= smax;

    match cond {
        IntCC::Equal => {
            if la == ha && lb == hb {
                Some(la == lb)
            } else if ha < lb || hb < la {
                Some(false)
            } else {
                None
            }
        }
        IntCC::NotEqual => {
            if la == ha && lb == hb {
                Some(la != lb)
            } else if ha < lb || hb < la {
                Some(true)
            } else {
                None
            }
        }
        IntCC::UnsignedLessThan => {
            if ha < lb {
                Some(true)
            } else if la >= hb {
                Some(false)
            } else {
                None
            }
        }
        IntCC::UnsignedLessThanOrEqual => {
            if ha <= lb {
                Some(true)
            } else if la > hb {
                Some(false)
            } else {
                None
            }
        }
        IntCC::UnsignedGreaterThan => {
            if la > hb {
                Some(true)
            } else if ha <= lb {
                Some(false)
            } else {
                None
            }
        }
        IntCC::UnsignedGreaterThanOrEqual => {
            if la >= hb {
                Some(true)
            } else if ha < lb {
                Some(false)
            } else {
                None
            }
        }
        IntCC::SignedLessThan if both_non_negative => {
            if ha < lb {
                Some(true)
            } else if la >= hb {
                Some(false)
            } else {
                None
            }
        }
        IntCC::SignedLessThanOrEqual if both_non_negative => {
            if ha <= lb {
                Some(true)
            } else if la > hb {
                Some(false)
            } else {
                None
            }
        }
        IntCC::SignedGreaterThan if both_non_negative => {
            if la > hb {
                Some(true)
            } else if ha <= lb {
                Some(false)
            } else {
                None
            }
        }
        IntCC::SignedGreaterThanOrEqual if both_non_negative => {
            if la >= hb {
                Some(true)
            } else if ha < lb {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    }
}
