//! What a body holds, as the inliner measures it: its cold blocks, its loops, its size and the calls it makes.

use super::FUNCTION_NAMESPACE;
use crate::object::function::Prepared;
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::EntitySet;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{self, Block, ExternalName, Opcode};
use cranelift_codegen::traversals::Dfs;
use std::collections::{BTreeMap, BTreeSet};

/// The unit-local functions whose one reference in the whole unit is a single plain `call`: no second call, no
/// `try_call` or tail call, no `func_addr`, and no address in the unit's data (`addressed`). Taking that call in
/// leaves the function unreferenced, so its body moves rather than being copied.
pub(super) fn single_calls(functions: &[&Prepared], addressed: &BTreeSet<u32>) -> BTreeSet<u32> {
    let mut calls: BTreeMap<u32, usize> = BTreeMap::new();
    let mut referenced_otherwise = addressed.clone();
    for function in functions {
        let body = &function.body;
        for inst in body.layout.blocks().flat_map(|block| body.layout.block_insts(block)) {
            let (func_ref, plain_call) = match body.dfg.insts[inst] {
                ir::InstructionData::Call { opcode, func_ref, .. } => (func_ref, opcode == Opcode::Call),
                ir::InstructionData::TryCall { func_ref, .. } | ir::InstructionData::FuncAddr { func_ref, .. } => {
                    (func_ref, false)
                }
                _ => continue,
            };
            let Some(id) = unit_callee(body, func_ref) else {
                continue;
            };
            if plain_call {
                *calls.entry(id).or_default() += 1;
            } else {
                referenced_otherwise.insert(id);
            }
        }
    }
    let single = |function: &&&Prepared| {
        let id = function.id.as_u32();
        let called_once = calls.get(&id) == Some(&1);
        function.local && called_once && !referenced_otherwise.contains(&id)
    };
    functions.iter().filter(single).map(|function| function.id.as_u32()).collect()
}

/// The module function id of each direct `call` in the body that names a function by the module's numbering, in
/// layout order, once per call.
pub(super) fn direct_callees(body: &ir::Function) -> impl Iterator<Item = u32> + '_ {
    let instructions = body.layout.blocks().flat_map(|block| body.layout.block_insts(block));
    instructions.filter_map(|inst| match body.dfg.insts[inst] {
        ir::InstructionData::Call { func_ref, .. } => unit_callee(body, func_ref),
        _ => None,
    })
}

/// The module function id a call names, when it names a function by the module's numbering.
pub(super) fn unit_callee(caller: &ir::Function, callee: ir::FuncRef) -> Option<u32> {
    let ExternalName::User(reference) = caller.dfg.ext_funcs[callee].name else {
        return None;
    };
    let name = &caller.params.user_named_funcs()[reference];
    let function_name = name.namespace == FUNCTION_NAMESPACE;
    function_name.then_some(name.index)
}

/// Blocks that belong to at least one natural loop (determined by backedges `u -> h` where `h` dominates `u`);
/// `cfg` is the body's. The sets here and in [`cold_blocks`] are one bit a block: every block of a body is put in
/// and asked for, which in ordered sets was the larger part of what the inliner's measuring cost.
pub(super) fn loop_blocks(body: &ir::Function, cfg: &ControlFlowGraph) -> EntitySet<Block> {
    let domtree = DominatorTree::with_function(body, cfg);
    let blocks = body.dfg.num_blocks();
    let mut in_loop: EntitySet<Block> = EntitySet::with_capacity(blocks);
    let mut loop_body: EntitySet<Block> = EntitySet::with_capacity(blocks);
    let mut stack = Vec::new();

    for block in body.layout.blocks() {
        if !domtree.is_reachable(block) {
            continue;
        }
        for succ in cfg.succ_iter(block) {
            if domtree.dominates(succ, block, &body.layout) {
                loop_body.clear();
                loop_body.insert(succ);
                in_loop.insert(succ);
                if loop_body.insert(block) {
                    in_loop.insert(block);
                    stack.push(block);
                }
                while let Some(node) = stack.pop() {
                    for pred in cfg.pred_iter(node) {
                        if domtree.is_reachable(pred.block) && loop_body.insert(pred.block) {
                            in_loop.insert(pred.block);
                            stack.push(pred.block);
                        }
                    }
                }
            }
        }
    }
    in_loop
}

/// Blocks that are only reachable through a `cold` block or cannot reach any return instruction (e.g. panic / trap
/// paths); `cfg` is the body's.
pub(super) fn cold_blocks(body: &ir::Function, cfg: &ControlFlowGraph) -> EntitySet<Block> {
    let blocks = body.dfg.num_blocks();
    let mut cold: EntitySet<Block> = EntitySet::with_capacity(blocks);
    let Some(entry) = body.layout.entry_block() else {
        return cold;
    };

    let mut hot_reachable: EntitySet<Block> = EntitySet::with_capacity(blocks);
    if !body.layout.is_cold(entry) {
        let mut stack = vec![entry];
        hot_reachable.insert(entry);
        while let Some(block) = stack.pop() {
            for succ in cfg.succ_iter(block) {
                if !body.layout.is_cold(succ) && hot_reachable.insert(succ) {
                    stack.push(succ);
                }
            }
        }
    }

    let mut can_return: EntitySet<Block> = EntitySet::with_capacity(blocks);
    let mut rev_stack = Vec::new();
    for block in body.layout.blocks() {
        let returns = body.layout.last_inst(block).is_some_and(|inst| body.dfg.insts[inst].opcode().is_return());
        if returns && can_return.insert(block) {
            rev_stack.push(block);
        }
    }
    while let Some(block) = rev_stack.pop() {
        for pred in cfg.pred_iter(block) {
            if can_return.insert(pred.block) {
                rev_stack.push(pred.block);
            }
        }
    }

    for block in body.layout.blocks() {
        if !hot_reachable.contains(block) || !can_return.contains(block) {
            cold.insert(block);
        }
    }
    cold
}

/// The instructions in the body's layout.
pub(super) fn instruction_count(body: &ir::Function) -> usize {
    body.layout.blocks().map(|block| body.layout.block_insts(block).count()).sum()
}

/// Instructions in non-cold blocks, excluding `nop`s and single-instruction jump forwarders.
pub(super) fn hot_instruction_count(body: &ir::Function, cold: &EntitySet<Block>) -> usize {
    let mut count = 0;
    for block in body.layout.blocks() {
        if cold.contains(block) {
            continue;
        }
        let mut block_non_nop = 0usize;
        let mut last_is_jump = false;
        for inst in body.layout.block_insts(block) {
            let op = body.dfg.insts[inst].opcode();
            if op == Opcode::Nop {
                continue;
            }
            block_non_nop += 1;
            last_is_jump = op == Opcode::Jump;
        }
        if block_non_nop == 1 && last_is_jump {
            continue;
        }
        count += block_non_nop;
    }
    count
}

/// Whether the body holds nothing the rules of the module keep out.
pub(super) fn plain_body(body: &ir::Function) -> bool {
    let no_dynamic_slots = body.dynamic_stack_slots.is_empty();
    let reachable = Dfs::new().pre_order_iter(body).count();
    let every_block_reached = reachable == body.layout.blocks().count();
    let instructions = body.layout.blocks().flat_map(|block| body.layout.block_insts(block));
    let plain_instructions = instructions.map(|inst| body.dfg.insts[inst].opcode()).all(|opcode| {
        !matches!(opcode, Opcode::TryCall | Opcode::TryCallIndirect | Opcode::ReturnCall | Opcode::ReturnCallIndirect)
    });
    no_dynamic_slots && every_block_reached && plain_instructions
}
