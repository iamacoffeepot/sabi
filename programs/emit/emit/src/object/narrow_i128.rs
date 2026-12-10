//! Pre-mid-end lowering and simplification of `i128` operations into `i64` pairs.
//!
//! `clif-to-wasm` legalizes `i128` into `(lo, hi)` `i64` pairs during lowering, after Cranelift's mid-end
//! has already finished. As a result, constant shifts like `x >> 64` expand into full 25-instruction variable
//! shift sequences, widening multiplies like `(a as u128) * (b as u128)` keep dead `al * 0` / `0 * bl`
//! cross-products, and dead halves (`lo` or `hi`) are never eliminated.
//!
//! This pass lowers common `i128` arithmetic, shifts, bitwise operations, reductions, and zero-high comparisons
//! into explicit `i64` operations joined by `iconcat`/`isplit` right before `MidEndEarly`. Cranelift's
//! mid-end then constant-folds, simplifies, and dead-code-eliminates the resulting `i64` IR, while
//! `clif-to-wasm`'s `legalize_i128` maps `iconcat`/`isplit` back to zero-cost `(lo, hi)` register pairs.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{Endianness, Function, Inst, InstBuilder, InstructionData, Opcode, Value, ValueDef, types};
use std::collections::HashMap;

/// What one run of the pass rewrote.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rewritten {
    pub(super) ops: usize,
}

impl Rewritten {
    pub(super) const fn any(self) -> bool {
        self.ops > 0
    }
}

/// Fast check: whether `func` contains any `i128` instruction worth inspecting.
pub(super) fn has_i128(func: &Function) -> bool {
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            for &res in func.dfg.inst_results(inst) {
                if func.dfg.value_type(res) == types::I128 {
                    return true;
                }
            }
            for &arg in func.dfg.inst_args(inst) {
                if func.dfg.value_type(arg) == types::I128 {
                    return true;
                }
            }
        }
    }
    false
}

/// Splits little-endian `load.i128` and `store.i128` instructions into pairs of `i64` accesses
/// joined by `iconcat`/`isplit`. Running before `Promote` lets `Promote` lift stack slots that
/// contain `i128`/`u128` fields (such as `FoldHasher`) into SSA registers.
pub(super) fn split_memory(func: &mut Function) -> Rewritten {
    if !has_i128(func) {
        return Rewritten::default();
    }
    let mut rewrites = 0usize;
    let blocks: Vec<_> = func.layout.blocks().collect();
    for block in blocks {
        let mut next = func.layout.first_inst(block);
        while let Some(inst) = next {
            next = func.layout.next_inst(inst);
            match func.dfg.insts[inst] {
                InstructionData::Load { opcode: Opcode::Load, arg, flags, offset } => {
                    let res = func.dfg.first_result(inst);
                    if func.dfg.value_type(res) != types::I128 {
                        continue;
                    }
                    let mem_flags = func.dfg.mem_flags[flags];
                    if mem_flags.explicit_endianness() == Some(Endianness::Big) {
                        continue;
                    }
                    let lo_off: i32 = offset.into();
                    let Some(hi_off) = lo_off.checked_add(8) else {
                        continue;
                    };
                    let addr = func.dfg.resolve_aliases(arg);
                    let concat = {
                        let mut pos = FuncCursor::new(func).at_inst(inst);
                        let lo = pos.ins().load(types::I64, mem_flags, addr, lo_off);
                        let hi = pos.ins().load(types::I64, mem_flags, addr, hi_off);
                        pos.ins().iconcat(lo, hi)
                    };
                    replace_single_result(func, inst, res, concat);
                    rewrites += 1;
                }
                InstructionData::Store { opcode: Opcode::Store, args: [val, arg], flags, offset } => {
                    let val = func.dfg.resolve_aliases(val);
                    if func.dfg.value_type(val) != types::I128 {
                        continue;
                    }
                    let mem_flags = func.dfg.mem_flags[flags];
                    if mem_flags.explicit_endianness() == Some(Endianness::Big) {
                        continue;
                    }
                    let lo_off: i32 = offset.into();
                    let Some(hi_off) = lo_off.checked_add(8) else {
                        continue;
                    };
                    let addr = func.dfg.resolve_aliases(arg);
                    {
                        let mut pos = FuncCursor::new(func).at_inst(inst);
                        let (lo, hi) = pos.ins().isplit(val);
                        pos.ins().store(mem_flags, lo, addr, lo_off);
                        pos.ins().store(mem_flags, hi, addr, hi_off);
                    }
                    func.layout.remove_inst(inst);
                    rewrites += 1;
                }
                _ => {}
            }
        }
    }
    Rewritten { ops: rewrites }
}

/// Lowers `i128` shifts, multiplies, bitwise ops, adds/subs, reductions, splits, and zero-high comparisons
/// into `i64` pairs before `MidEndEarly`.
pub(super) fn rewrite(func: &mut Function, domtree: &DominatorTree) -> Rewritten {
    let mut pairs: HashMap<Value, (Value, Value)> = HashMap::new();
    let mut rewrites = 0usize;

    let rpo: Vec<_> = domtree.cfg_rpo().copied().collect();
    for block in rpo {
        let mut next = func.layout.first_inst(block);
        while let Some(inst) = next {
            next = func.layout.next_inst(inst);
            if rewrite_inst(func, inst, &mut pairs) {
                rewrites += 1;
            }
        }
    }
    Rewritten { ops: rewrites }
}

fn rewrite_inst(func: &mut Function, inst: Inst, pairs: &mut HashMap<Value, (Value, Value)>) -> bool {
    let results = func.dfg.inst_results(inst);
    if results.is_empty() {
        return false;
    }

    match func.dfg.insts[inst] {
        InstructionData::Binary { opcode: Opcode::Iconcat, args: [lo, hi] } => {
            let res = results[0];
            let lo = func.dfg.resolve_aliases(lo);
            let hi = func.dfg.resolve_aliases(hi);
            pairs.insert(res, (lo, hi));
            false
        }
        InstructionData::Unary { opcode: Opcode::Isplit, arg } => {
            let arg = func.dfg.resolve_aliases(arg);
            let Some(&(lo, hi)) = pairs.get(&arg) else {
                return false;
            };
            let [old_lo, old_hi] = [results[0], results[1]];
            func.dfg.clear_results(inst);
            func.dfg.change_to_alias(old_lo, lo);
            func.dfg.change_to_alias(old_hi, hi);
            func.layout.remove_inst(inst);
            true
        }
        InstructionData::Unary { opcode: Opcode::Uextend, arg } if func.dfg.value_type(results[0]) == types::I128 => {
            let res = results[0];
            let arg = func.dfg.resolve_aliases(arg);
            let arg_ty = func.dfg.value_type(arg);
            let mut pos = FuncCursor::new(func).at_inst(inst);
            let lo = if arg_ty == types::I64 {
                arg
            } else {
                pos.ins().uextend(types::I64, arg)
            };
            let hi = pos.ins().iconst(types::I64, 0);
            let concat = pos.ins().iconcat(lo, hi);
            replace_single_result(func, inst, res, concat);
            pairs.insert(concat, (lo, hi));
            pairs.insert(res, (lo, hi));
            true
        }
        InstructionData::Unary { opcode: Opcode::Sextend, arg } if func.dfg.value_type(results[0]) == types::I128 => {
            let res = results[0];
            let arg = func.dfg.resolve_aliases(arg);
            let arg_ty = func.dfg.value_type(arg);
            let mut pos = FuncCursor::new(func).at_inst(inst);
            let lo = if arg_ty == types::I64 {
                arg
            } else {
                pos.ins().sextend(types::I64, arg)
            };
            let shift63 = pos.ins().iconst(types::I64, 63);
            let hi = pos.ins().sshr(lo, shift63);
            let concat = pos.ins().iconcat(lo, hi);
            replace_single_result(func, inst, res, concat);
            pairs.insert(concat, (lo, hi));
            pairs.insert(res, (lo, hi));
            true
        }
        InstructionData::Unary { opcode: Opcode::Ireduce, arg }
            if func.dfg.value_type(func.dfg.resolve_aliases(arg)) == types::I128 =>
        {
            let res = results[0];
            let res_ty = func.dfg.value_type(res);
            let arg = func.dfg.resolve_aliases(arg);
            let Some(&(lo, _)) = pairs.get(&arg) else {
                return false;
            };
            let narrowed = if res_ty == types::I64 {
                lo
            } else {
                FuncCursor::new(func).at_inst(inst).ins().ireduce(res_ty, lo)
            };
            replace_single_result(func, inst, res, narrowed);
            true
        }
        InstructionData::Binary { opcode: op @ (Opcode::Ishl | Opcode::Ushr | Opcode::Sshr), args: [x, amt] }
            if func.dfg.value_type(results[0]) == types::I128 =>
        {
            let res = results[0];
            let x = func.dfg.resolve_aliases(x);
            let amt = func.dfg.resolve_aliases(amt);
            if let Some(const_amt) = const_shift_amount(func, amt, pairs) {
                let k = (const_amt as u64) & 127;
                if k == 0 {
                    replace_single_result(func, inst, res, x);
                    if let Some(&pair) = pairs.get(&x) {
                        pairs.insert(res, pair);
                    }
                    return true;
                }
                let (lo, hi) = resolve_pair(func, inst, x, pairs);
                let (new_lo, new_hi) = emit_const_shift(func, inst, op, lo, hi, k as i64);
                let concat = FuncCursor::new(func).at_inst(inst).ins().iconcat(new_lo, new_hi);
                replace_single_result(func, inst, res, concat);
                pairs.insert(concat, (new_lo, new_hi));
                pairs.insert(res, (new_lo, new_hi));
                return true;
            }
            // Variable shift where the high half is statically zero.
            if matches!(op, Opcode::Ishl | Opcode::Ushr)
                && let Some(&(lo, hi)) = pairs.get(&x)
                && is_zero(func, hi)
            {
                let amt64 = shift_amt_to_i64(func, inst, amt, pairs);
                let (new_lo, new_hi) = emit_zero_hi_var_shift(func, inst, op, lo, amt64);
                let concat = FuncCursor::new(func).at_inst(inst).ins().iconcat(new_lo, new_hi);
                replace_single_result(func, inst, res, concat);
                pairs.insert(concat, (new_lo, new_hi));
                pairs.insert(res, (new_lo, new_hi));
                return true;
            }
            false
        }
        InstructionData::Binary { opcode: Opcode::Imul, args: [a, b] }
            if func.dfg.value_type(results[0]) == types::I128 =>
        {
            let res = results[0];
            let a = func.dfg.resolve_aliases(a);
            let b = func.dfg.resolve_aliases(b);
            let (al, ah) = resolve_pair(func, inst, a, pairs);
            let (bl, bh) = resolve_pair(func, inst, b, pairs);
            let ah_zero = is_zero(func, ah);
            let bh_zero = is_zero(func, bh);
            let mut pos = FuncCursor::new(func).at_inst(inst);
            let lo = pos.ins().imul(al, bl);
            let h0 = pos.ins().umulhi(al, bl);
            let hi = match (ah_zero, bh_zero) {
                (true, true) => h0,
                (true, false) => {
                    let h1 = pos.ins().imul(al, bh);
                    pos.ins().iadd(h0, h1)
                }
                (false, true) => {
                    let h2 = pos.ins().imul(ah, bl);
                    pos.ins().iadd(h0, h2)
                }
                (false, false) => {
                    let h1 = pos.ins().imul(al, bh);
                    let h2 = pos.ins().imul(ah, bl);
                    let sum = pos.ins().iadd(h0, h1);
                    pos.ins().iadd(sum, h2)
                }
            };
            let concat = pos.ins().iconcat(lo, hi);
            replace_single_result(func, inst, res, concat);
            pairs.insert(concat, (lo, hi));
            pairs.insert(res, (lo, hi));
            true
        }
        InstructionData::Binary { opcode: op @ (Opcode::Band | Opcode::Bor | Opcode::Bxor), args: [a, b] }
            if func.dfg.value_type(results[0]) == types::I128 =>
        {
            let res = results[0];
            let a = func.dfg.resolve_aliases(a);
            let b = func.dfg.resolve_aliases(b);
            if !pairs.contains_key(&a) && !pairs.contains_key(&b) {
                return false;
            }
            let (al, ah) = resolve_pair(func, inst, a, pairs);
            let (bl, bh) = resolve_pair(func, inst, b, pairs);
            let lo = emit_bitop_i64(func, inst, op, al, bl);
            let hi = emit_bitop_i64(func, inst, op, ah, bh);
            let concat = FuncCursor::new(func).at_inst(inst).ins().iconcat(lo, hi);
            replace_single_result(func, inst, res, concat);
            pairs.insert(concat, (lo, hi));
            pairs.insert(res, (lo, hi));
            true
        }
        InstructionData::Binary { opcode: op @ (Opcode::Iadd | Opcode::Isub), args: [a, b] }
            if func.dfg.value_type(results[0]) == types::I128 =>
        {
            let res = results[0];
            let a = func.dfg.resolve_aliases(a);
            let b = func.dfg.resolve_aliases(b);
            if !pairs.contains_key(&a) && !pairs.contains_key(&b) {
                return false;
            }
            let (al, ah) = resolve_pair(func, inst, a, pairs);
            let (bl, bh) = resolve_pair(func, inst, b, pairs);
            let ah_zero = is_zero(func, ah);
            let bh_zero = is_zero(func, bh);
            let mut pos = FuncCursor::new(func).at_inst(inst);
            let (lo, hi) = if op == Opcode::Iadd {
                let lo = pos.ins().iadd(al, bl);
                let carry_b = pos.ins().icmp(IntCC::UnsignedLessThan, lo, al);
                let carry = pos.ins().uextend(types::I64, carry_b);
                let hi = match (ah_zero, bh_zero) {
                    (true, true) => carry,
                    (true, false) => pos.ins().iadd(bh, carry),
                    (false, true) => pos.ins().iadd(ah, carry),
                    (false, false) => {
                        let sum = pos.ins().iadd(ah, bh);
                        pos.ins().iadd(sum, carry)
                    }
                };
                (lo, hi)
            } else {
                let lo = pos.ins().isub(al, bl);
                let borrow_b = pos.ins().icmp(IntCC::UnsignedLessThan, al, bl);
                let borrow = pos.ins().uextend(types::I64, borrow_b);
                let hi = match (ah_zero, bh_zero) {
                    (false, true) => pos.ins().isub(ah, borrow),
                    _ => {
                        let diff = pos.ins().isub(ah, bh);
                        pos.ins().isub(diff, borrow)
                    }
                };
                (lo, hi)
            };
            let concat = pos.ins().iconcat(lo, hi);
            replace_single_result(func, inst, res, concat);
            pairs.insert(concat, (lo, hi));
            pairs.insert(res, (lo, hi));
            true
        }
        InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args: [a, b] }
            if func.dfg.value_type(func.dfg.resolve_aliases(a)) == types::I128 =>
        {
            let res = results[0];
            let a = func.dfg.resolve_aliases(a);
            let b = func.dfg.resolve_aliases(b);
            let (Some(&(al, ah)), Some(&(bl, bh))) = (pairs.get(&a), pairs.get(&b)) else {
                return false;
            };
            if is_zero(func, ah) && is_zero(func, bh) {
                let is_unsigned_or_eq = matches!(
                    cond,
                    IntCC::Equal
                        | IntCC::NotEqual
                        | IntCC::UnsignedLessThan
                        | IntCC::UnsignedLessThanOrEqual
                        | IntCC::UnsignedGreaterThan
                        | IntCC::UnsignedGreaterThanOrEqual
                );
                if is_unsigned_or_eq {
                    let cmp = FuncCursor::new(func).at_inst(inst).ins().icmp(cond, al, bl);
                    replace_single_result(func, inst, res, cmp);
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

fn replace_single_result(func: &mut Function, inst: Inst, old_res: Value, new_val: Value) {
    func.dfg.clear_results(inst);
    func.dfg.change_to_alias(old_res, new_val);
    func.layout.remove_inst(inst);
}

fn resolve_pair(func: &mut Function, at: Inst, value: Value, pairs: &HashMap<Value, (Value, Value)>) -> (Value, Value) {
    if let Some(&pair) = pairs.get(&value) {
        return pair;
    }
    FuncCursor::new(func).at_inst(at).ins().isplit(value)
}

fn emit_const_shift(func: &mut Function, at: Inst, op: Opcode, lo: Value, hi: Value, k: i64) -> (Value, Value) {
    let hi_zero = is_zero(func, hi);
    let lo_zero = is_zero(func, lo);
    let mut pos = FuncCursor::new(func).at_inst(at);
    match op {
        Opcode::Ushr => {
            let zero = pos.ins().iconst(types::I64, 0);
            if k == 64 {
                (hi, zero)
            } else if k > 64 {
                if hi_zero {
                    (zero, zero)
                } else {
                    let amt = pos.ins().iconst(types::I64, k - 64);
                    (pos.ins().ushr(hi, amt), zero)
                }
            } else if hi_zero {
                let amt = pos.ins().iconst(types::I64, k);
                (pos.ins().ushr(lo, amt), zero)
            } else {
                let amt = pos.ins().iconst(types::I64, k);
                let inv = pos.ins().iconst(types::I64, 64 - k);
                let lo_part = pos.ins().ushr(lo, amt);
                let carry = pos.ins().ishl(hi, inv);
                (pos.ins().bor(lo_part, carry), pos.ins().ushr(hi, amt))
            }
        }
        Opcode::Ishl => {
            let zero = pos.ins().iconst(types::I64, 0);
            if k == 64 {
                (zero, lo)
            } else if k > 64 {
                if lo_zero {
                    (zero, zero)
                } else {
                    let amt = pos.ins().iconst(types::I64, k - 64);
                    (zero, pos.ins().ishl(lo, amt))
                }
            } else if lo_zero {
                let amt = pos.ins().iconst(types::I64, k);
                (zero, pos.ins().ishl(hi, amt))
            } else {
                let amt = pos.ins().iconst(types::I64, k);
                let inv = pos.ins().iconst(types::I64, 64 - k);
                let new_lo = pos.ins().ishl(lo, amt);
                let carry = pos.ins().ushr(lo, inv);
                let new_hi = if hi_zero {
                    carry
                } else {
                    let hi_part = pos.ins().ishl(hi, amt);
                    pos.ins().bor(hi_part, carry)
                };
                (new_lo, new_hi)
            }
        }
        Opcode::Sshr => {
            let s63 = pos.ins().iconst(types::I64, 63);
            if k == 64 {
                (hi, pos.ins().sshr(hi, s63))
            } else if k > 64 {
                let amt = pos.ins().iconst(types::I64, k - 64);
                (pos.ins().sshr(hi, amt), pos.ins().sshr(hi, s63))
            } else {
                let amt = pos.ins().iconst(types::I64, k);
                let inv = pos.ins().iconst(types::I64, 64 - k);
                let lo_part = pos.ins().ushr(lo, amt);
                let carry = pos.ins().ishl(hi, inv);
                (pos.ins().bor(lo_part, carry), pos.ins().sshr(hi, amt))
            }
        }
        _ => unreachable!(),
    }
}

fn emit_zero_hi_var_shift(func: &mut Function, at: Inst, op: Opcode, lo: Value, amt64: Value) -> (Value, Value) {
    let mut pos = FuncCursor::new(func).at_inst(at);
    let mask127 = pos.ins().iconst(types::I64, 127);
    let mask63 = pos.ins().iconst(types::I64, 63);
    let c64 = pos.ins().iconst(types::I64, 64);
    let zero = pos.ins().iconst(types::I64, 0);
    let amt = pos.ins().band(amt64, mask127);
    let s = pos.ins().band(amt, mask63);
    let big = pos.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, amt, c64);
    match op {
        Opcode::Ushr => {
            let lo_s = pos.ins().ushr(lo, s);
            let new_lo = pos.ins().select(big, zero, lo_s);
            (new_lo, zero)
        }
        Opcode::Ishl => {
            let lo_s = pos.ins().ishl(lo, s);
            let one = pos.ins().iconst(types::I64, 1);
            let inv = pos.ins().isub(mask63, s);
            let shifted_one = pos.ins().ushr(lo, one);
            let carry = pos.ins().ushr(shifted_one, inv);
            let new_lo = pos.ins().select(big, zero, lo_s);
            let new_hi = pos.ins().select(big, lo_s, carry);
            (new_lo, new_hi)
        }
        _ => unreachable!(),
    }
}

fn emit_bitop_i64(func: &mut Function, at: Inst, op: Opcode, a: Value, b: Value) -> Value {
    let a_zero = is_zero(func, a);
    let b_zero = is_zero(func, b);
    match op {
        Opcode::Band => {
            if a_zero {
                return a;
            }
            if b_zero {
                return b;
            }
            FuncCursor::new(func).at_inst(at).ins().band(a, b)
        }
        Opcode::Bor => {
            if a_zero {
                return b;
            }
            if b_zero {
                return a;
            }
            FuncCursor::new(func).at_inst(at).ins().bor(a, b)
        }
        Opcode::Bxor => {
            if a_zero {
                return b;
            }
            if b_zero {
                return a;
            }
            FuncCursor::new(func).at_inst(at).ins().bxor(a, b)
        }
        _ => unreachable!(),
    }
}

fn shift_amt_to_i64(func: &mut Function, at: Inst, amt: Value, pairs: &HashMap<Value, (Value, Value)>) -> Value {
    match func.dfg.value_type(amt) {
        types::I128 => resolve_pair(func, at, amt, pairs).0,
        types::I64 => amt,
        _ => FuncCursor::new(func).at_inst(at).ins().uextend(types::I64, amt),
    }
}

fn const_shift_amount(func: &Function, value: Value, pairs: &HashMap<Value, (Value, Value)>) -> Option<i64> {
    let value = func.dfg.resolve_aliases(value);
    if func.dfg.value_type(value) == types::I128 {
        let &(lo, _) = pairs.get(&value)?;
        return constant(func, lo);
    }
    constant(func, value)
}

fn constant(func: &Function, value: Value) -> Option<i64> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
        InstructionData::Unary { opcode: Opcode::Uextend | Opcode::Sextend | Opcode::Ireduce, arg } => {
            constant(func, arg)
        }
        _ => None,
    }
}

fn is_zero(func: &Function, value: Value) -> bool {
    constant(func, value) == Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_codegen::flowgraph::ControlFlowGraph;

    #[test]
    fn foldhash_widening_mul_and_shift64_drops_cross_products_and_var_shift() {
        let text = "function u0:0(i64, i64) -> i64 system_v {
        block0(v0: i64, v1: i64):
            v2 = uextend.i128 v0
            v3 = uextend.i128 v1
            v4 = imul v2, v3
            v5 = ireduce.i64 v4
            v6 = iconst.i32 64
            v7 = ushr v4, v6
            v8 = ireduce.i64 v7
            v9 = bxor v5, v8
            return v9
        }";
        let mut func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        let cfg = ControlFlowGraph::with_function(&func);
        let domtree = DominatorTree::with_function(&func, &cfg);
        let res = rewrite(&mut func, &domtree);
        assert!(res.any());
        let ir = func.display().to_string();
        assert!(ir.contains("imul v0, v1"), "ir:\n{ir}");
        assert!(ir.contains("umulhi v0, v1"), "ir:\n{ir}");
        assert!(!ir.contains("ushr"), "constant >> 64 must emit zero shifts:\n{ir}");
        assert!(!ir.contains("ireduce"), "ireduce must resolve directly to lo/hi:\n{ir}");
    }

    #[test]
    fn ryu_u64_by_u128_mul_and_const_shift_over_64() {
        let text = "function u0:0(i64, i128) -> i64 system_v {
        block0(v0: i64, v1: i128):
            v2 = uextend.i128 v0
            v3 = imul v2, v1
            v4 = iconst.i32 67
            v5 = ushr v3, v4
            v6 = ireduce.i64 v5
            return v6
        }";
        let mut func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        let cfg = ControlFlowGraph::with_function(&func);
        let domtree = DominatorTree::with_function(&func, &cfg);
        let res = rewrite(&mut func, &domtree);
        assert!(res.any());
        let ir = func.display().to_string();
        assert!(ir.contains("umulhi"), "ir:\n{ir}");
        assert!(ir.contains("iconst.i64 3"), ">> 67 must become hi >> 3:\n{ir}");
        assert_eq!(ir.matches("imul ").count(), 2, "only lo*lo and al*bh (no ah*bl):\n{ir}");
    }
    #[test]
    fn splits_i128_memory_ops_into_i64_pairs() {
        let text = "function u0:0(i32, i32) system_v {
        block0(v0: i32, v1: i32):
            v2 = load.i128 notrap v0
            store.i128 notrap v2, v1
            return
        }";
        let mut func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        let res = split_memory(&mut func);
        assert_eq!(res.ops, 2);
        let ir = func.display().to_string();
        assert!(!ir.contains("load.i128"), "ir:\n{ir}");
        assert!(!ir.contains("store.i128"), "ir:\n{ir}");
        assert!(ir.contains("load.i64 notrap v0+8"), "ir:\n{ir}");
        assert!(ir.contains("store notrap") && ir.contains("v1+8"), "ir:\n{ir}");
    }
}
