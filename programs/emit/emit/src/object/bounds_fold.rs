//! Unsigned range folding and trivial branch simplification on Cranelift IR.
//!
//! Cranelift's egraph mid-end does not track unsigned value ranges across `uextend`, `uload8`/`uload16`, `band`,
//! `ushr`, or acyclic merge parameters. As a result, common Rust idioms keep redundant checks and switches in the
//! emitted WASM:
//! - indexing a 256-entry lookup table by a `u8` (`uextend.i32(i8) <u 256` or `(x & 255) <u 256`) emits a
//!   `panic_bounds_check` branch on every byte;
//! - matching on a 2-variant `Option`/`Result`/`bool` whose discriminant is proven in `{0, 1}` emits a `br_table`
//!   with an unreachable default trap block instead of a plain `brif`.
//!
//! This pass computes sound `[umin, umax]` unsigned bounds in reverse postorder over reachable blocks, folds
//! statically determined `icmp` instructions to constants, turns constant `brif`/`br_table` into unconditional
//! `jump`, and lowers `br_table` whose index is proven in `{0, 1}` into `brif`.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    Block, BlockArg, BlockCall, Function, InstBuilder, InstructionData, Opcode, Type, Value, types,
};
use std::collections::BTreeMap;

/// What one run of the pass simplified.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Folded {
    /// Comparisons replaced by constant `0` or `1`.
    pub(super) comparisons: usize,
    /// Conditional branches or jump tables turned into simpler control flow (`jump` or `brif`).
    pub(super) branches: usize,
}

impl Folded {
    pub(super) const fn any(self) -> bool {
        self.comparisons > 0 || self.branches > 0
    }
}

/// Folds statically known unsigned integer comparisons and simplifies constant or binary-range branches.
pub(super) fn fold(func: &mut Function) -> Folded {
    let mut stats = Folded::default();
    let cfg = ControlFlowGraph::with_function(func);
    let domtree = DominatorTree::with_function(func, &cfg);
    let order: Vec<Block> = domtree.cfg_postorder().iter().rev().copied().collect();

    let mut rpo_index: BTreeMap<Block, usize> = BTreeMap::new();
    for (index, &block) in order.iter().enumerate() {
        rpo_index.insert(block, index);
    }

    let mut ranges: BTreeMap<Value, (u64, u64)> = BTreeMap::new();

    for &block in &order {
        compute_block_param_ranges(func, &cfg, &rpo_index, block, &mut ranges);

        let insts: Vec<_> = func.layout.block_insts(block).collect();
        for inst in insts {
            let data = func.dfg.insts[inst];
            match data {
                InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args } => {
                    let result = func.dfg.first_result(inst);
                    let lhs = func.dfg.resolve_aliases(args[0]);
                    let rhs = func.dfg.resolve_aliases(args[1]);
                    let op_ty = func.dfg.value_type(lhs);
                    if let Some(folded) =
                        eval_icmp(cond, op_ty, range_of(func, &ranges, lhs), range_of(func, &ranges, rhs))
                    {
                        let res_ty = func.dfg.value_type(result);
                        let bit = u64::from(folded);
                        let new_val = FuncCursor::new(func).at_inst(inst).ins().iconst(res_ty, i64::from(folded));
                        func.dfg.clear_results(inst);
                        func.dfg.change_to_alias(result, new_val);
                        func.layout.remove_inst(inst);
                        ranges.insert(new_val, (bit, bit));
                        stats.comparisons += 1;
                    } else {
                        ranges.insert(result, (0, 1));
                    }
                }
                InstructionData::Brif { opcode: Opcode::Brif, arg, blocks } => {
                    let cond = func.dfg.resolve_aliases(arg);
                    if let Some((lo, hi)) = range_of(func, &ranges, cond)
                        && lo == hi
                    {
                        let taken = if lo != 0 {
                            blocks[0]
                        } else {
                            blocks[1]
                        };
                        let (dest, dest_args) = block_call_parts(func, taken);
                        FuncCursor::new(func).at_inst(inst).ins().jump(dest, &dest_args);
                        func.layout.remove_inst(inst);
                        stats.branches += 1;
                    }
                }
                InstructionData::BranchTable { opcode: Opcode::BrTable, arg, table } => {
                    let index = func.dfg.resolve_aliases(arg);
                    if let Some((lo, hi)) = range_of(func, &ranges, index) {
                        let slice_len = func.dfg.jump_tables[table].as_slice().len();
                        if lo == hi {
                            let target = usize::try_from(lo)
                                .ok()
                                .and_then(|idx| func.dfg.jump_tables[table].as_slice().get(idx).copied())
                                .unwrap_or_else(|| func.dfg.jump_tables[table].default_block());
                            let (dest, dest_args) = block_call_parts(func, target);
                            FuncCursor::new(func).at_inst(inst).ins().jump(dest, &dest_args);
                            func.layout.remove_inst(inst);
                            stats.branches += 1;
                        } else if hi <= 1 && slice_len >= 2 {
                            let b0 = func.dfg.jump_tables[table].as_slice()[0];
                            let b1 = func.dfg.jump_tables[table].as_slice()[1];
                            let (b0_block, b0_args) = block_call_parts(func, b0);
                            let (b1_block, b1_args) = block_call_parts(func, b1);
                            FuncCursor::new(func)
                                .at_inst(inst)
                                .ins()
                                .brif(index, b1_block, &b1_args, b0_block, &b0_args);
                            func.layout.remove_inst(inst);
                            stats.branches += 1;
                        }
                    }
                }
                _ => {
                    if let Some((result, range)) = infer_inst_range(func, inst, &ranges) {
                        ranges.insert(result, range);
                    }
                }
            }
        }
    }

    stats
}

fn block_call_parts(func: &Function, call: BlockCall) -> (Block, Vec<BlockArg>) {
    let block = call.block(&func.dfg.value_lists);
    let args = call.args(&func.dfg.value_lists).collect();
    (block, args)
}

fn compute_block_param_ranges(
    func: &Function,
    cfg: &ControlFlowGraph,
    rpo_index: &BTreeMap<Block, usize>,
    block: Block,
    ranges: &mut BTreeMap<Value, (u64, u64)>,
) {
    let params = func.dfg.block_params(block);
    if params.is_empty() {
        return;
    }
    let Some(&my_rpo) = rpo_index.get(&block) else {
        return;
    };

    let mut preds = Vec::new();
    for pred in cfg.pred_iter(block) {
        let Some(&pred_rpo) = rpo_index.get(&pred.block) else {
            continue;
        };
        if pred_rpo >= my_rpo {
            // Backedge or loop header: skip acyclic join inference.
            return;
        }
        preds.push(pred.inst);
    }
    if preds.is_empty() {
        return;
    }

    let mut incoming: Vec<Option<(u64, u64)>> = vec![None; params.len()];
    let mut valid = vec![true; params.len()];

    for pred_inst in preds {
        for call in func.dfg.insts[pred_inst].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables) {
            if call.block(&func.dfg.value_lists) != block {
                continue;
            }
            for (index, arg) in call.args(&func.dfg.value_lists).enumerate() {
                if index >= params.len() || !valid[index] {
                    continue;
                }
                let Some(val) = arg.as_value() else {
                    valid[index] = false;
                    continue;
                };
                let val = func.dfg.resolve_aliases(val);
                let Some((lo, hi)) = range_of(func, ranges, val) else {
                    valid[index] = false;
                    continue;
                };
                incoming[index] = Some(match incoming[index] {
                    Some((cur_lo, cur_hi)) => (cur_lo.min(lo), cur_hi.max(hi)),
                    None => (lo, hi),
                });
            }
        }
    }

    for (index, &param) in params.iter().enumerate() {
        if valid[index]
            && let Some(range) = incoming[index]
            && let Some(mask) = int_mask(func.dfg.value_type(param))
        {
            ranges.insert(param, (range.0.min(mask), range.1.min(mask)));
        }
    }
}

fn infer_inst_range(
    func: &Function,
    inst: cranelift_codegen::ir::Inst,
    ranges: &BTreeMap<Value, (u64, u64)>,
) -> Option<(Value, (u64, u64))> {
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
            let arg = func.dfg.resolve_aliases(arg);
            let src_mask = int_mask(func.dfg.value_type(arg))?;
            let (lo, hi) = range_of(func, ranges, arg).unwrap_or((0, src_mask));
            (lo.min(src_mask), hi.min(src_mask))
        }
        InstructionData::Unary { opcode: Opcode::Ireduce, arg } => {
            let arg = func.dfg.resolve_aliases(arg);
            let (lo, hi) = range_of(func, ranges, arg)?;
            if hi <= mask {
                (lo, hi)
            } else {
                (0, mask)
            }
        }
        InstructionData::Binary { opcode: Opcode::Band, args } => {
            let (la, ha) = range_of(func, ranges, func.dfg.resolve_aliases(args[0]))?;
            let (lb, hb) = range_of(func, ranges, func.dfg.resolve_aliases(args[1]))?;
            if la == ha && lb == hb {
                let c = (la & lb) & mask;
                (c, c)
            } else {
                (0, ha.min(hb) & mask)
            }
        }
        InstructionData::Binary { opcode: Opcode::Bor, args } => {
            let (la, ha) = range_of(func, ranges, func.dfg.resolve_aliases(args[0]))?;
            let (lb, hb) = range_of(func, ranges, func.dfg.resolve_aliases(args[1]))?;
            if la == ha && lb == hb {
                let c = (la | lb) & mask;
                (c, c)
            } else {
                let hi = (pow2_mask(ha) | pow2_mask(hb)) & mask;
                (la.max(lb), hi)
            }
        }
        InstructionData::Binary { opcode: Opcode::Bxor, args } => {
            let (la, ha) = range_of(func, ranges, func.dfg.resolve_aliases(args[0]))?;
            let (lb, hb) = range_of(func, ranges, func.dfg.resolve_aliases(args[1]))?;
            if la == ha && lb == hb {
                let c = (la ^ lb) & mask;
                (c, c)
            } else {
                let hi = (pow2_mask(ha) | pow2_mask(hb)) & mask;
                (0, hi)
            }
        }
        InstructionData::Binary { opcode: Opcode::Ushr, args } => {
            let (la, ha) = range_of(func, ranges, func.dfg.resolve_aliases(args[0]))?;
            let (lb, hb) = range_of(func, ranges, func.dfg.resolve_aliases(args[1]))?;
            if lb == hb {
                let shift = (lb & u64::from(ty.bits() - 1)) as u32;
                (la >> shift, ha >> shift)
            } else {
                (0, ha)
            }
        }
        InstructionData::Binary { opcode: Opcode::Ishl, args } => {
            let (la, ha) = range_of(func, ranges, func.dfg.resolve_aliases(args[0]))?;
            let (lb, hb) = range_of(func, ranges, func.dfg.resolve_aliases(args[1]))?;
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
            let (la, ha) = range_of(func, ranges, func.dfg.resolve_aliases(args[0]))?;
            let (lb, hb) = range_of(func, ranges, func.dfg.resolve_aliases(args[1]))?;
            if lb == hb && lb > 0 {
                (la / lb, ha / lb)
            } else {
                (0, ha)
            }
        }
        InstructionData::Binary { opcode: Opcode::Urem, args } => {
            let (_, ha) = range_of(func, ranges, func.dfg.resolve_aliases(args[0]))?;
            let (lb, hb) = range_of(func, ranges, func.dfg.resolve_aliases(args[1]))?;
            if lb == hb && lb > 0 {
                (0, ha.min(lb - 1))
            } else {
                (0, ha)
            }
        }
        InstructionData::Binary { opcode: Opcode::Iadd, args } => {
            let (la, ha) = range_of(func, ranges, func.dfg.resolve_aliases(args[0]))?;
            let (lb, hb) = range_of(func, ranges, func.dfg.resolve_aliases(args[1]))?;
            if ha.checked_add(hb).is_some_and(|hi| hi <= mask) {
                (la + lb, ha + hb)
            } else {
                (0, mask)
            }
        }
        InstructionData::Binary { opcode: Opcode::Isub, args } => {
            let (la, ha) = range_of(func, ranges, func.dfg.resolve_aliases(args[0]))?;
            let (lb, hb) = range_of(func, ranges, func.dfg.resolve_aliases(args[1]))?;
            if la >= hb {
                (la - hb, ha - lb)
            } else {
                (0, mask)
            }
        }
        InstructionData::Ternary { opcode: Opcode::Select, args } => {
            let (la, ha) = range_of(func, ranges, func.dfg.resolve_aliases(args[1]))?;
            let (lb, hb) = range_of(func, ranges, func.dfg.resolve_aliases(args[2]))?;
            (la.min(lb), ha.max(hb))
        }
        _ => (0, mask),
    };

    Some((result, range))
}

fn range_of(func: &Function, ranges: &BTreeMap<Value, (u64, u64)>, value: Value) -> Option<(u64, u64)> {
    let value = func.dfg.resolve_aliases(value);
    if let Some(&r) = ranges.get(&value) {
        return Some(r);
    }
    int_mask(func.dfg.value_type(value)).map(|mask| (0, mask))
}

fn int_mask(ty: Type) -> Option<u64> {
    match ty {
        types::I8 => Some(u64::from(u8::MAX)),
        types::I16 => Some(u64::from(u16::MAX)),
        types::I32 => Some(u64::from(u32::MAX)),
        types::I64 => Some(u64::MAX),
        _ => None,
    }
}

fn signed_max(ty: Type) -> Option<u64> {
    match ty {
        types::I8 => Some(i8::MAX as u64),
        types::I16 => Some(i16::MAX as u64),
        types::I32 => Some(i32::MAX as u64),
        types::I64 => Some(i64::MAX as u64),
        _ => None,
    }
}

fn pow2_mask(value: u64) -> u64 {
    if value == 0 {
        0
    } else {
        u64::MAX >> value.leading_zeros()
    }
}

fn eval_icmp(cond: IntCC, ty: Type, lhs: Option<(u64, u64)>, rhs: Option<(u64, u64)>) -> Option<bool> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Function {
        cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
    }

    fn verify(func: &Function) {
        let flags = cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder());
        cranelift_codegen::verify_function(func, &flags).unwrap();
    }

    #[test]
    fn u8_table_bounds_check_folds_and_kills_panic_branch() {
        let mut func = parse(
            "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                v1 = uload8.i32 v0
                v2 = iconst.i32 256
                v3 = icmp ult v1, v2
                brif v3, block1, block2
            block1:
                return v1
            block2:
                trap user1
            }",
        );
        let folded = fold(&mut func);
        assert_eq!(folded, Folded { comparisons: 1, branches: 1 });
        verify(&func);
    }

    #[test]
    fn masked_bounds_check_folds() {
        let mut func = parse(
            "function u0:0(i32) -> i8 system_v {
            block0(v0: i32):
                v1 = iconst.i32 255
                v2 = band v0, v1
                v3 = iconst.i32 256
                v4 = icmp ult v2, v3
                return v4
            }",
        );
        let folded = fold(&mut func);
        assert_eq!(folded.comparisons, 1);
        verify(&func);
    }

    #[test]
    fn binary_discriminant_br_table_lowers_to_brif() {
        let mut func = parse(
            "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                brif v0, block1, block2
            block1:
                v1 = iconst.i32 0
                jump block3(v1)
            block2:
                v2 = iconst.i32 1
                jump block3(v2)
            block3(v3: i32):
                br_table v3, block6, [block4, block5]
            block4:
                v4 = iconst.i32 10
                return v4
            block5:
                v5 = iconst.i32 20
                return v5
            block6:
                trap user1
            }",
        );
        let folded = fold(&mut func);
        assert_eq!(folded.branches, 1);
        verify(&func);
    }

    #[test]
    fn unbounded_br_table_is_kept() {
        let mut func = parse(
            "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                br_table v0, block3, [block1, block2]
            block1:
                v1 = iconst.i32 10
                return v1
            block2:
                v2 = iconst.i32 20
                return v2
            block3:
                trap user1
            }",
        );
        let folded = fold(&mut func);
        assert_eq!(folded, Folded::default());
        verify(&func);
    }
}
