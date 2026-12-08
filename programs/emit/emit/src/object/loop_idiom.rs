//! Loop idiom recognition on optimised Cranelift IR.
//!
//! Cranelift has no loop-deletion or `memset`-recognition pass, so two patterns that Rust produces frequently
//! survive into WASM:
//! - empty finite counting loops (such as `Vec<T>::drop` after a trivial `drop_in_place::<T>` is inlined);
//! - constant-byte fill loops (`while ptr != end { *ptr = 0; ptr += stride; }`, such as `slice::fill(0)`).
//!
//! Running after Cranelift's mid-end lets those loops appear in canonical SSA form. Because `promote.rs` lifts
//! live frame slots into block parameters, loop headers often carry loop-invariant pass-through parameters alongside
//! the induction variable; both passes preserve the header block so pass-through parameters stay defined and keep
//! dominating the loop exit.
//!
//! Each rewrite preserves exact trapping and termination semantics:
//! - an empty counting loop is deleted only when its controlling induction variable's step (`+1` or `-1` on `==`,
//!   or `+1` on `<u` / `<s`) guarantees termination in finite steps with no observable side effects;
//! - a constant-byte store loop is replaced by a `memset` call (which `clif-to-wasm` lowers to `memory.fill`),
//!   guarded by the loop's original entry check so zero-iteration calls never execute `memory.fill`, and only when
//!   `end - start` is statically a multiple of the store width.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::condcodes::{CondCode, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockCall, Endianness, ExtFuncData, ExternalName, Function, Inst, InstBuilder, InstructionData,
    Opcode, Signature, Type, Value, ValueDef, types,
};
use std::collections::BTreeSet;

/// What one run of the pass rewrote.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rewritten {
    /// Empty finite counting loops replaced by a jump to their exit.
    pub(super) empty_loops: usize,
    /// Constant-byte store loops replaced by `memset` (`memory.fill`).
    pub(super) memset_loops: usize,
}

impl Rewritten {
    pub(super) const fn any(self) -> bool {
        self.empty_loops > 0 || self.memset_loops > 0
    }
}

/// Whether some block with parameters ends in a conditional branch: every loop taken here has such a header. It
/// costs one look at each block's last instruction, and leaves most bodies before any analysis of them.
pub(super) fn tests_a_parameter(func: &Function) -> bool {
    let mut blocks = func.layout.blocks().filter(|&block| !func.dfg.block_params(block).is_empty());
    blocks.any(|block| {
        let last = func.layout.last_inst(block);
        last.is_some_and(|inst| func.dfg.insts[inst].opcode() == Opcode::Brif)
    })
}

/// Rewrites canonical empty counting loops and constant-byte fill loops in `func`, with a graph and a dominator
/// tree of its own.
#[cfg(test)]
pub(super) fn rewrite(func: &mut Function, pointer_type: Type, memset_name: &ExternalName) -> Rewritten {
    let cfg = ControlFlowGraph::with_function(func);
    let domtree = DominatorTree::with_function(func, &cfg);
    rewrite_flow(func, &cfg, &domtree, pointer_type, memset_name)
}

/// Rewrites canonical empty counting loops and constant-byte fill loops in `func`. `cfg` and `domtree` are the
/// body's as it is given; a loop rewritten leaves them stale.
pub(super) fn rewrite_flow(
    func: &mut Function,
    cfg: &ControlFlowGraph,
    domtree: &DominatorTree,
    pointer_type: Type,
    memset_name: &ExternalName,
) -> Rewritten {
    let mut stats = Rewritten::default();

    let candidates: Vec<Block> = func.layout.blocks().collect();
    let mut touched_blocks: BTreeSet<Block> = BTreeSet::new();

    for header in candidates {
        if touched_blocks.contains(&header) || !domtree.is_reachable(header) {
            continue;
        }
        let Some(loop_shape) = match_two_block_loop(func, cfg, domtree, header) else {
            continue;
        };
        if touched_blocks.contains(&loop_shape.body) || touched_blocks.contains(&loop_shape.exit_block) {
            continue;
        }
        if !values_confined(func, &loop_shape) {
            continue;
        }

        if let Some(empty) = match_empty_counting_loop(func, &loop_shape) {
            apply_empty_loop(func, &loop_shape, empty);
            touched_blocks.insert(header);
            touched_blocks.insert(loop_shape.body);
            stats.empty_loops += 1;
            continue;
        }

        if let Some(memset) = match_memset_loop(func, cfg, &loop_shape, pointer_type) {
            apply_memset_loop(func, &loop_shape, memset, pointer_type, memset_name);
            touched_blocks.insert(header);
            touched_blocks.insert(loop_shape.body);
            stats.memset_loops += 1;
        }
    }

    stats
}

/// A canonical two-block loop: `header(params...)` compares one induction parameter `iv` against a loop-invariant
/// `bound` and branches to `body` or `exit`; `body` has `header` as its sole predecessor and jumps back to
/// `header(back_args...)` with `iv + step` in `iv_index`.
struct TwoBlockLoop {
    header: Block,
    body: Block,
    iv: Value,
    iv_index: usize,
    iv_type: Type,
    /// Header parameters whose backedge passes them back unchanged; these remain valid after the loop.
    passthrough_params: BTreeSet<Value>,
    /// Header parameters (other than `iv`) that vary across iterations; allowed only if confined to the loop.
    varying_aux_params: BTreeSet<Value>,
    bound: Value,
    /// Condition under which the loop exits (`iv <exit_cc> bound`).
    exit_cc: IntCC,
    exit_call: BlockCall,
    exit_block: Block,
    step: i64,
    step_inst: Inst,
    body_jump_inst: Inst,
}

fn match_two_block_loop(
    func: &Function,
    cfg: &ControlFlowGraph,
    domtree: &DominatorTree,
    header: Block,
) -> Option<TwoBlockLoop> {
    let params = func.dfg.block_params(header);
    if params.is_empty() {
        return None;
    }

    let brif_inst = func.layout.last_inst(header)?;
    let InstructionData::Brif { opcode: Opcode::Brif, arg: cond, blocks } = func.dfg.insts[brif_inst] else {
        return None;
    };
    let cond = func.dfg.resolve_aliases(cond);

    for inst in func.layout.block_insts(header) {
        if inst == brif_inst {
            break;
        }
        if !is_pure_instruction(func, inst) {
            return None;
        }
    }

    let (cmp_cc, lhs, rhs) = match_icmp(func, cond)?;
    let (iv, iv_index, normalized_cc, bound) = if let Some(index) = params.iter().position(|&p| p == lhs)
        && strictly_dominates_value(func, domtree, rhs, header)
    {
        (lhs, index, cmp_cc, rhs)
    } else if let Some(index) = params.iter().position(|&p| p == rhs)
        && strictly_dominates_value(func, domtree, lhs, header)
    {
        (rhs, index, cmp_cc.swap_args(), lhs)
    } else {
        return None;
    };

    let iv_type = func.dfg.value_type(iv);
    if !matches!(iv_type, types::I32 | types::I64) {
        return None;
    }

    let then_call = blocks[0];
    let else_call = blocks[1];
    let then_block = then_call.block(&func.dfg.value_lists);
    let else_block = else_call.block(&func.dfg.value_lists);

    let (body, exit_call, exit_block, exit_cc) = if is_backedge_body(func, cfg, header, then_block, then_call) {
        (then_block, else_call, else_block, normalized_cc.complement())
    } else if is_backedge_body(func, cfg, header, else_block, else_call) {
        (else_block, then_call, then_block, normalized_cc)
    } else {
        return None;
    };

    if body == header || exit_block == header || exit_block == body {
        return None;
    }

    let has_entry = cfg.pred_iter(header).any(|pred| pred.block != body);
    if !has_entry {
        return None;
    }

    let body_jump_inst = func.layout.last_inst(body)?;
    let InstructionData::Jump { opcode: Opcode::Jump, destination } = func.dfg.insts[body_jump_inst] else {
        return None;
    };
    if destination.block(&func.dfg.value_lists) != header {
        return None;
    }
    let back_args: Vec<Value> = destination
        .args(&func.dfg.value_lists)
        .map(|arg| arg.as_value().map(|v| func.dfg.resolve_aliases(v)))
        .collect::<Option<Vec<_>>>()?;
    if back_args.len() != params.len() {
        return None;
    }

    let next_iv = back_args[iv_index];
    let (step_inst, step) = match_iv_step(func, next_iv, iv)?;

    let mut passthrough_params = BTreeSet::new();
    let mut varying_aux_params = BTreeSet::new();
    for (index, (&param, &back_arg)) in params.iter().zip(&back_args).enumerate() {
        if index == iv_index {
            continue;
        }
        if back_arg == param {
            passthrough_params.insert(param);
        } else {
            varying_aux_params.insert(param);
        }
    }

    Some(TwoBlockLoop {
        header,
        body,
        iv,
        iv_index,
        iv_type,
        passthrough_params,
        varying_aux_params,
        bound,
        exit_cc,
        exit_call,
        exit_block,
        step,
        step_inst,
        body_jump_inst,
    })
}

fn is_backedge_body(func: &Function, cfg: &ControlFlowGraph, header: Block, candidate: Block, call: BlockCall) -> bool {
    if candidate == header || call.len(&func.dfg.value_lists) != 0 {
        return false;
    }
    let mut preds = cfg.pred_iter(candidate);
    let Some(first) = preds.next() else {
        return false;
    };
    if first.block != header || preds.next().is_some() {
        return false;
    }
    let Some(last) = func.layout.last_inst(candidate) else {
        return false;
    };
    matches!(
        func.dfg.insts[last],
        InstructionData::Jump { opcode: Opcode::Jump, destination }
            if destination.block(&func.dfg.value_lists) == header
    )
}

pub(super) fn match_icmp(func: &Function, value: Value) -> Option<(IntCC, Value, Value)> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args } => {
            Some((cond, func.dfg.resolve_aliases(args[0]), func.dfg.resolve_aliases(args[1])))
        }
        _ => None,
    }
}

fn match_iv_step(func: &Function, next_iv: Value, iv: Value) -> Option<(Inst, i64)> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(next_iv) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::Binary { opcode: Opcode::Iadd, args } => {
            let a = func.dfg.resolve_aliases(args[0]);
            let b = func.dfg.resolve_aliases(args[1]);
            if a == iv {
                const_int(func, b).map(|c| (inst, c))
            } else if b == iv {
                const_int(func, a).map(|c| (inst, c))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// How deep [`const_int`] reads through arithmetic. What it is for is never tall: the frontend writes a pointer's
/// step as `imul 1, 4` and a count of chunks as `udiv (imul 1, 4), 4`.
const CONSTANT_DEPTH: u32 = 4;

/// The constant `value` is, as `iconst` holds its own: the bits above the value's width are clear. It is read
/// through integer arithmetic on constants, which only a mid-end run folds, so that the loops this module and its
/// siblings take are the same ones whether or not that run is on.
pub(super) fn const_int(func: &Function, value: Value) -> Option<i64> {
    constant_within(func, value, CONSTANT_DEPTH).map(u64::cast_signed)
}

fn constant_within(func: &Function, value: Value, depth: u32) -> Option<u64> {
    let value = func.dfg.resolve_aliases(value);
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits().cast_unsigned()),
        InstructionData::Binary { opcode, args } if depth > 0 => {
            let left = constant_within(func, args[0], depth - 1)?;
            let right = constant_within(func, args[1], depth - 1)?;
            folded(opcode, left, right, func.dfg.value_type(value))
        }
        _ => None,
    }
}

/// `left <opcode> right` at the width of `ty`, for the operations the frontend writes on sizes and counts. A
/// division by zero has no value.
fn folded(opcode: Opcode, left: u64, right: u64, ty: Type) -> Option<u64> {
    if !matches!(ty, types::I8 | types::I16 | types::I32 | types::I64) {
        return None;
    }
    let bits = ty.bits();
    let result = match opcode {
        Opcode::Iadd => left.wrapping_add(right),
        Opcode::Isub => left.wrapping_sub(right),
        Opcode::Imul => left.wrapping_mul(right),
        Opcode::Ishl => left << (right % u64::from(bits)),
        Opcode::Udiv => left.checked_div(right)?,
        Opcode::Urem => left.checked_rem(right)?,
        _ => return None,
    };
    Some(result & (u64::MAX >> (u64::BITS - bits)))
}

fn strictly_dominates_value(func: &Function, domtree: &DominatorTree, value: Value, target: Block) -> bool {
    let value = func.dfg.resolve_aliases(value);
    let def_block = match func.dfg.value_def(value) {
        ValueDef::Result(inst, _) => func.layout.inst_block(inst),
        ValueDef::Param(block, _) => Some(block),
        ValueDef::Union(..) => None,
    };
    def_block.is_some_and(|block| block != target && domtree.dominates(block, target, &func.layout))
}

pub(super) fn is_pure_instruction(func: &Function, inst: Inst) -> bool {
    let op = func.dfg.insts[inst].opcode();
    !op.can_store()
        && !op.can_load()
        && !op.is_call()
        && !op.can_trap()
        && !op.is_branch()
        && !op.is_return()
        && !op.is_terminator()
        && !op.other_side_effects()
}

/// Checks that no varying value defined inside `{header, body}` is used outside `{header, body}`, except possibly
/// `iv` as an argument to `exit_call` (which is valid only when `exit_cc == Equal`). Loop-invariant pass-through
/// parameters of `header` are allowed to escape because `header` stays intact and keeps dominating `exit_block`.
fn values_confined(func: &Function, lp: &TwoBlockLoop) -> bool {
    let mut varying_defined = BTreeSet::new();
    varying_defined.insert(lp.iv);
    varying_defined.extend(lp.varying_aux_params.iter().copied());
    for &block in &[lp.header, lp.body] {
        for inst in func.layout.block_insts(block) {
            for &res in func.dfg.inst_results(inst) {
                varying_defined.insert(res);
            }
        }
    }
    debug_assert!(lp.passthrough_params.iter().all(|p| !varying_defined.contains(p)));

    for block in func.layout.blocks() {
        if block == lp.header || block == lp.body {
            continue;
        }
        for inst in func.layout.block_insts(block) {
            for arg in func.dfg.inst_values(inst) {
                if varying_defined.contains(&func.dfg.resolve_aliases(arg)) {
                    return false;
                }
            }
        }
    }

    for arg in lp.exit_call.args(&func.dfg.value_lists) {
        if let Some(v) = arg.as_value() {
            let v = func.dfg.resolve_aliases(v);
            if varying_defined.contains(&v) && !(v == lp.iv && lp.exit_cc == IntCC::Equal) {
                return false;
            }
        }
    }
    true
}

struct EmptyLoop;

fn match_empty_counting_loop(func: &Function, lp: &TwoBlockLoop) -> Option<EmptyLoop> {
    for inst in func.layout.block_insts(lp.body) {
        if inst == lp.body_jump_inst {
            break;
        }
        if !is_pure_instruction(func, inst) {
            return None;
        }
    }

    let guaranteed_finite = match lp.exit_cc {
        IntCC::Equal => lp.step == 1 || lp.step == -1,
        IntCC::UnsignedGreaterThanOrEqual | IntCC::SignedGreaterThanOrEqual => lp.step == 1,
        _ => false,
    };
    guaranteed_finite.then_some(EmptyLoop)
}

fn apply_empty_loop(func: &mut Function, lp: &TwoBlockLoop, _: EmptyLoop) {
    let exit_args: Vec<_> = lp
        .exit_call
        .args(&func.dfg.value_lists)
        .map(|arg| match arg.as_value() {
            Some(v) if func.dfg.resolve_aliases(v) == lp.iv => lp.bound.into(),
            _ => arg,
        })
        .collect();

    clear_block_insts(func, lp.header);
    let mut cursor = FuncCursor::new(func).at_bottom(lp.header);
    cursor.ins().jump(lp.exit_block, &exit_args);
}

struct MemsetLoop {
    byte: u8,
}

fn match_memset_loop(
    func: &Function,
    cfg: &ControlFlowGraph,
    lp: &TwoBlockLoop,
    pointer_type: Type,
) -> Option<MemsetLoop> {
    if lp.iv_type != pointer_type {
        return None;
    }
    if !matches!(lp.exit_cc, IntCC::Equal | IntCC::UnsignedGreaterThanOrEqual) {
        return None;
    }

    let mut found_store: Option<(u32, u8)> = None;
    for inst in func.layout.block_insts(lp.body) {
        if inst == lp.body_jump_inst || inst == lp.step_inst {
            continue;
        }
        if is_pure_instruction(func, inst) {
            continue;
        }
        if found_store.is_some() {
            return None;
        }
        let (width, byte) = match_splatted_store(func, inst, lp.iv)?;
        found_store = Some((width, byte));
    }

    let (width, byte) = found_store?;
    if lp.step != i64::from(width) {
        return None;
    }

    let mut entry_count = 0usize;
    for entry_pred in cfg.pred_iter(lp.header).filter(|pred| pred.block != lp.body) {
        let start = entry_argument(func, entry_pred.inst, lp.header, lp.iv_index)?;
        if !is_aligned_end(func, start, lp.bound, u64::from(width)) {
            return None;
        }
        entry_count += 1;
    }
    if entry_count == 0 {
        return None;
    }

    Some(MemsetLoop { byte })
}

fn entry_argument(func: &Function, branch_inst: Inst, target: Block, param_index: usize) -> Option<Value> {
    let call = func.dfg.insts[branch_inst]
        .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
        .iter()
        .find(|call| call.block(&func.dfg.value_lists) == target)?;
    let arg = call.args(&func.dfg.value_lists).nth(param_index)?.as_value()?;
    Some(func.dfg.resolve_aliases(arg))
}

/// Matches a plain store at `[iv + 0]` of a constant whose bytes are all equal to `b`, returning `(width_bytes, b)`.
fn match_splatted_store(func: &Function, inst: Inst, iv: Value) -> Option<(u32, u8)> {
    let InstructionData::Store { opcode, args, offset, .. } = func.dfg.insts[inst] else {
        return None;
    };
    if i32::from(offset) != 0 {
        return None;
    }
    let little_endian = func.dfg.insts[inst]
        .memflags_data(&func.dfg)
        .is_none_or(|flags| flags.explicit_endianness() != Some(Endianness::Big));
    if !little_endian {
        return None;
    }
    let addr = func.dfg.resolve_aliases(args[1]);
    if addr != iv {
        return None;
    }
    let stored_val = func.dfg.resolve_aliases(args[0]);
    let imm = const_int(func, stored_val)?;
    let width = match opcode {
        Opcode::Store => func.dfg.value_type(stored_val).bytes(),
        Opcode::Istore8 => 1,
        Opcode::Istore16 => 2,
        Opcode::Istore32 => 4,
        _ => return None,
    };
    let byte = splatted_byte(imm, width)?;
    Some((width, byte))
}

pub(super) fn splatted_byte(value: i64, width: u32) -> Option<u8> {
    let byte = (value & 0xff) as u8;
    let matches = match width {
        1 => true,
        2 => (value as u16) == u16::from_ne_bytes([byte; 2]),
        4 => (value as u32) == u32::from_ne_bytes([byte; 4]),
        8 => (value as u64) == u64::from_ne_bytes([byte; 8]),
        _ => false,
    };
    matches.then_some(byte)
}

/// Proves that `end.wrapping_sub(start)` is a multiple of `stride` (for `stride == 1`, always true; for `2`/`4`/`8`,
/// checks `end == start + (x << s)` or `start + (x * k)` or `start + const`).
fn is_aligned_end(func: &Function, start: Value, end: Value, stride: u64) -> bool {
    if stride == 1 {
        return true;
    }
    let ValueDef::Result(inst, 0) = func.dfg.value_def(end) else {
        return false;
    };
    let delta = match func.dfg.insts[inst] {
        InstructionData::Binary { opcode: Opcode::Iadd, args } => {
            let a = func.dfg.resolve_aliases(args[0]);
            let b = func.dfg.resolve_aliases(args[1]);
            if a == start {
                b
            } else if b == start {
                a
            } else {
                return false;
            }
        }
        _ => return false,
    };
    is_multiple_of(func, delta, stride)
}

fn is_multiple_of(func: &Function, value: Value, stride: u64) -> bool {
    if let Some(c) = const_int(func, value) {
        return c.cast_unsigned().is_multiple_of(stride);
    }
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return false;
    };
    match func.dfg.insts[inst] {
        InstructionData::Binary { opcode: Opcode::Ishl, args } => const_int(func, args[1])
            .is_some_and(|shift| (0..64).contains(&shift) && (1u64 << shift).is_multiple_of(stride)),
        InstructionData::Binary { opcode: Opcode::Imul, args } => {
            const_int(func, args[0]).is_some_and(|c| c.cast_unsigned().is_multiple_of(stride))
                || const_int(func, args[1]).is_some_and(|c| c.cast_unsigned().is_multiple_of(stride))
        }
        _ => false,
    }
}

fn apply_memset_loop(
    func: &mut Function,
    lp: &TwoBlockLoop,
    memset: MemsetLoop,
    pointer_type: Type,
    memset_name: &ExternalName,
) {
    let exit_args: Vec<_> = lp
        .exit_call
        .args(&func.dfg.value_lists)
        .map(|arg| match arg.as_value() {
            Some(v) if func.dfg.resolve_aliases(v) == lp.iv => lp.bound.into(),
            _ => arg,
        })
        .collect();

    let mut sig = Signature::new(func.signature.call_conv);
    sig.params.push(AbiParam::new(pointer_type));
    sig.params.push(AbiParam::new(types::I32));
    sig.params.push(AbiParam::new(pointer_type));
    sig.returns.push(AbiParam::new(pointer_type));
    let sig_ref = func.import_signature(sig);
    let memset_func = func.import_function(ExtFuncData {
        name: memset_name.clone(),
        signature: sig_ref,
        colocated: false,
        patchable: false,
    });

    clear_block_insts(func, lp.body);
    let mut cursor = FuncCursor::new(func).at_bottom(lp.body);
    let len = cursor.ins().isub(lp.bound, lp.iv);
    let byte_val = cursor.ins().iconst(types::I32, i64::from(memset.byte));
    cursor.ins().call(memset_func, &[lp.iv, byte_val, len]);
    cursor.ins().jump(lp.exit_block, &exit_args);
}

fn clear_block_insts(func: &mut Function, block: Block) {
    let insts: Vec<Inst> = func.layout.block_insts(block).collect();
    for inst in insts {
        func.layout.remove_inst(inst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_codegen::ir::LibCall;

    fn parse(text: &str) -> Function {
        cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
    }

    fn verify(func: &Function) {
        let flags = cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder());
        cranelift_codegen::verify_function(func, &flags).unwrap();
    }

    #[test]
    fn empty_counting_loop_is_deleted() {
        let mut func = parse(
            "function u0:0(i32) system_v {
            block0(v0: i32):
                v1 = iconst.i32 0
                jump block1(v1)
            block1(v2: i32):
                v3 = icmp eq v2, v0
                brif v3, block3, block2
            block2:
                v5 = iconst.i32 1
                v4 = iadd v2, v5
                jump block1(v4)
            block3:
                return
            }",
        );
        let rewritten = rewrite(&mut func, types::I32, &ExternalName::LibCall(LibCall::Memset));
        assert_eq!(rewritten.empty_loops, 1);
        verify(&func);
    }

    #[test]
    fn empty_loop_with_passthrough_and_dead_aux_iv_is_deleted() {
        let mut func = parse(
            "function u0:0(i32, i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32, v2: i32):
                v3 = iconst.i32 0
                jump block1(v2, v0, v3)
            block1(v4: i32, v5: i32, v6: i32):
                v7 = icmp eq v6, v1
                brif v7, block3, block2
            block2:
                v8 = iconst.i32 4
                v9 = iadd v5, v8
                v10 = iconst.i32 1
                v11 = iadd v6, v10
                jump block1(v4, v9, v11)
            block3:
                return v4
            }",
        );
        let rewritten = rewrite(&mut func, types::I32, &ExternalName::LibCall(LibCall::Memset));
        assert_eq!(rewritten.empty_loops, 1);
        verify(&func);
    }

    #[test]
    fn zero_fill_loop_becomes_memset() {
        let mut func = parse(
            "function u0:0(i32, i32) system_v {
            block0(v0: i32, v1: i32):
                v8 = iconst.i32 2
                v2 = ishl v1, v8
                v3 = iadd v0, v2
                jump block1(v0)
            block1(v4: i32):
                v5 = icmp eq v4, v3
                brif v5, block3, block2
            block2:
                v6 = iconst.i32 0
                store v6, v4
                v9 = iconst.i32 4
                v7 = iadd v4, v9
                jump block1(v7)
            block3:
                return
            }",
        );
        let rewritten = rewrite(&mut func, types::I32, &ExternalName::LibCall(LibCall::Memset));
        assert_eq!(rewritten.memset_loops, 1);
        verify(&func);
    }

    #[test]
    fn zero_fill_loop_with_passthrough_param_becomes_memset() {
        let mut func = parse(
            "function u0:0(i32, i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32, v2: i32):
                v8 = iconst.i32 2
                v3 = ishl v1, v8
                v4 = iadd v0, v3
                jump block1(v2, v0)
            block1(v5: i32, v6: i32):
                v7 = icmp eq v6, v4
                brif v7, block3, block2
            block2:
                v9 = iconst.i32 0
                store notrap v9, v6
                v10 = iconst.i32 4
                v11 = iadd v6, v10
                jump block1(v5, v11)
            block3:
                return v5
            }",
        );
        let rewritten = rewrite(&mut func, types::I32, &ExternalName::LibCall(LibCall::Memset));
        assert_eq!(rewritten.memset_loops, 1);
        verify(&func);
    }

    /// The fill as the frontend writes it and only a mid-end run folds: the step is `1 * 4`, and each block starts
    /// with a `nop`. Catches a step read only when it is one `iconst`.
    #[test]
    fn zero_fill_loop_with_an_unfolded_step_becomes_memset() {
        let mut func = parse(
            "function u0:0(i32, i32) system_v {
            block0(v0: i32, v1: i32):
                v8 = iconst.i32 4
                v2 = imul v1, v8
                v3 = iadd v0, v2
                jump block1(v0)
            block1(v4: i32):
                nop
                v5 = icmp eq v4, v3
                brif v5, block3, block2
            block2:
                nop
                v9 = iconst.i32 1
                v10 = iconst.i32 4
                v11 = imul v9, v10
                v7 = iadd v4, v11
                v6 = iconst.i32 0
                store notrap v6, v4
                jump block1(v7)
            block3:
                return
            }",
        );
        let rewritten = rewrite(&mut func, types::I32, &ExternalName::LibCall(LibCall::Memset));
        assert_eq!(rewritten.memset_loops, 1);
        verify(&func);
    }

    /// The unsound neighbour: a step of `1 * 2` under a four-byte store ends two bytes past where a fill would.
    #[test]
    fn an_unfolded_step_narrower_than_the_store_is_not_rewritten_to_memset() {
        let mut func = parse(
            "function u0:0(i32, i32) system_v {
            block0(v0: i32, v1: i32):
                v8 = iconst.i32 4
                v2 = imul v1, v8
                v3 = iadd v0, v2
                jump block1(v0)
            block1(v4: i32):
                v5 = icmp eq v4, v3
                brif v5, block3, block2
            block2:
                v9 = iconst.i32 1
                v10 = iconst.i32 2
                v11 = imul v9, v10
                v7 = iadd v4, v11
                v6 = iconst.i32 0
                store notrap v6, v4
                jump block1(v7)
            block3:
                return
            }",
        );
        let rewritten = rewrite(&mut func, types::I32, &ExternalName::LibCall(LibCall::Memset));
        assert_eq!(rewritten.memset_loops, 0);
    }

    /// Catches a constant folded at another width than its own, a shift not taken modulo the width, and a division
    /// by zero read as a value.
    #[test]
    fn a_constant_is_read_through_arithmetic_at_its_own_width() {
        let func = parse(
            "function u0:0() system_v {
            block0:
                v0 = iconst.i32 0
                v1 = iconst.i32 1
                v2 = isub v0, v1
                v3 = iconst.i8 0x90
                v4 = iadd v3, v3
                v5 = udiv v1, v0
                v6 = iconst.i32 35
                v7 = ishl v1, v6
                return
            }",
        );
        let insts: Vec<Inst> = func.layout.blocks().flat_map(|block| func.layout.block_insts(block)).collect();
        let read = |nth: usize| const_int(&func, func.dfg.first_result(insts[nth]));

        assert_eq!(read(2), Some(0xffff_ffff));
        assert_eq!(read(4), Some(0x20));
        assert_eq!(read(5), None);
        assert_eq!(read(7), Some(8));
    }

    #[test]
    fn unaligned_end_is_not_rewritten_to_memset() {
        let mut func = parse(
            "function u0:0(i32, i32) system_v {
            block0(v0: i32, v1: i32):
                jump block1(v0)
            block1(v2: i32):
                v3 = icmp eq v2, v1
                brif v3, block3, block2
            block2:
                v4 = iconst.i32 0
                store v4, v2
                v6 = iconst.i32 4
                v5 = iadd v2, v6
                jump block1(v5)
            block3:
                return
            }",
        );
        let rewritten = rewrite(&mut func, types::I32, &ExternalName::LibCall(LibCall::Memset));
        assert_eq!(rewritten.memset_loops, 0);
    }
}
