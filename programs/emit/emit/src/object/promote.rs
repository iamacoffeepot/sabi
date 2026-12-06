//! Promotion of frame slots to SSA values (mem2reg): the step Cranelift's mid-end has no pass for.
//!
//! rustc_codegen_cranelift keeps a local in a stack slot by its type kind, not its layout (every struct, enum,
//! `Option`, closure, `Range` or slice iterator), and whenever a reference is taken through it. Every access is a
//! `stack_addr` and a plain `load` or `store` with no alias region, which Cranelift's alias analysis treats as a fence
//! for every region, so the mid-end forwards few of those loads and deletes none of those stores; and the lowering puts
//! every slot in the shadow stack in linear memory, which Wasmtime cannot keep in registers. This pass turns a slot
//! into SSA values when nothing but its own loads and stores can see it.
//!
//! A slot is promoted when every `stack_addr` of it is used only as the address operand of a plain `load` or `store`
//! (opcodes `load` and `store`, not the narrowing or extending forms; never a stored value, a call argument, a block
//! argument or an operand of anything else), each access lies inside the slot, any two accesses have the same offset
//! and type or do not overlap, every type is an integer of at most 64 bits, `f32`, `f64` or a 128-bit vector, and no access names an
//! explicit big-endian order. Each such piece of the slot becomes one variable. Block parameters go at the iterated
//! dominance frontier of its stores where it is live (pruned SSA), and values are renamed down the dominator tree. A
//! read with no reaching write reads zero: the slot held whatever the shadow stack held, and reading memory that was
//! never written is undefined behaviour in Rust. A slot that no instruction names at all goes too, so a function whose
//! slots all go has no frame.
//!
//! The function is left as it is when two branch instructions share one jump table (an argument added through one
//! would reach the other) or when a piece would need a parameter on the entry block.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::PrimaryMap;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{
    Block, ConstantData, Endianness, Function, Inst, InstBuilder, InstructionData, JumpTable, Opcode, StackSlot, Type,
    Value, types,
};
use std::collections::{BTreeMap, BTreeSet};

/// What one run of the pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Promoted {
    /// Slots taken out of the frame, dead ones included.
    pub(super) slots: usize,
    /// Loads and stores replaced by values.
    pub(super) accesses: usize,
}

/// The pieces of each slot: the type accessed at each offset.
type Pieces = BTreeMap<StackSlot, BTreeMap<i64, Type>>;

/// One plain load or store through a slot address.
#[derive(Clone, Copy)]
struct Access {
    slot: StackSlot,
    offset: i64,
    store: bool,
}

/// Promotes every slot of the function that the rules above allow. Returns what it did; nothing when it changed
/// nothing.
pub(super) fn promote(func: &mut Function) -> Promoted {
    let Some(entry) = func.layout.entry_block() else {
        return Promoted::default();
    };
    if func.sized_stack_slots.is_empty() || shares_a_jump_table(func) {
        return Promoted::default();
    }

    let (accesses, pieces, escaped) = survey(func);
    let mut promoted: BTreeSet<StackSlot> = pieces.keys().copied().filter(|slot| !escaped.contains(slot)).collect();
    let named: BTreeSet<StackSlot> = named_slots(func);
    for (slot, _) in func.sized_stack_slots.iter() {
        let untouched = !named.contains(&slot);
        if untouched {
            promoted.insert(slot);
        }
    }
    if promoted.is_empty() {
        return Promoted::default();
    }

    let mut variable_of: BTreeMap<(StackSlot, i64), usize> = BTreeMap::new();
    let mut variable_types: Vec<Type> = Vec::new();
    for slot in &promoted {
        for (&offset, &ty) in pieces.get(slot).into_iter().flatten() {
            variable_of.insert((*slot, offset), variable_types.len());
            variable_types.push(ty);
        }
    }
    let variable_at = |access: &Access| variable_of.get(&(access.slot, access.offset)).copied();

    let cfg = ControlFlowGraph::with_function(func);
    let domtree = DominatorTree::with_function(func, &cfg);
    let order: Vec<Block> = domtree.cfg_postorder().iter().rev().copied().collect();

    // Per block: the variables it writes, and those it reads before writing them.
    let mut written: BTreeMap<Block, BTreeSet<usize>> = BTreeMap::new();
    let mut exposed: BTreeMap<Block, BTreeSet<usize>> = BTreeMap::new();
    for block in func.layout.blocks() {
        let mut writes = BTreeSet::new();
        let mut reads = BTreeSet::new();
        for inst in func.layout.block_insts(block) {
            let Some(variable) = accesses.get(&inst).and_then(variable_at) else {
                continue;
            };
            if accesses[&inst].store {
                writes.insert(variable);
            } else if !writes.contains(&variable) {
                reads.insert(variable);
            }
        }
        written.insert(block, writes);
        exposed.insert(block, reads);
    }

    let live_in = liveness(&domtree, &cfg, &written, &exposed);
    let frontier = dominance_frontiers(&order, &cfg, &domtree);

    // Block parameters at the iterated frontier of each variable's stores, where it is live.
    let mut parameters: BTreeMap<Block, Vec<usize>> = BTreeMap::new();
    for variable in 0..variable_types.len() {
        let mut work: Vec<Block> = order.iter().copied().filter(|block| written[block].contains(&variable)).collect();
        let mut placed: BTreeSet<Block> = BTreeSet::new();
        while let Some(block) = work.pop() {
            for &join in frontier.get(&block).into_iter().flatten() {
                let live = live_in.get(&join).is_some_and(|set| set.contains(&variable));
                if live && placed.insert(join) {
                    parameters.entry(join).or_default().push(variable);
                    work.push(join);
                }
            }
        }
    }
    if parameters.contains_key(&entry) {
        return Promoted::default();
    }

    // Zeros for reads with no reaching write, at the top of the entry block: one per type that needs one.
    let any_unreachable = func.layout.blocks().any(|block| !domtree.is_reachable(block));
    let entry_live = live_in.get(&entry).cloned().unwrap_or_default();
    let mut zeros: Vec<(Type, Value)> = Vec::new();
    let mut cursor = FuncCursor::new(func).at_first_insertion_point(entry);
    for (variable, &ty) in variable_types.iter().enumerate() {
        let needed = any_unreachable || entry_live.contains(&variable);
        let made = zeros.iter().any(|(known, _)| *known == ty);
        if needed && !made {
            zeros.push((ty, zero(&mut cursor, ty)));
        }
    }
    let func = cursor.func;
    let zero_of = |ty: &Type| zeros.iter().find(|(known, _)| known == ty).map(|(_, value)| *value);
    let initial: Vec<Option<Value>> = variable_types.iter().map(zero_of).collect();

    // The parameters, made in layout order so that value numbers depend on nothing but the function.
    let mut parameter_value: BTreeMap<(Block, usize), Value> = BTreeMap::new();
    let layout: Vec<Block> = func.layout.blocks().collect();
    for &block in &layout {
        for &variable in parameters.get(&block).into_iter().flatten() {
            parameter_value.insert((block, variable), func.dfg.append_block_param(block, variable_types[variable]));
        }
    }

    // Rename in reverse postorder, each block starting from its immediate dominator's end; then the unreachable blocks,
    // from zero.
    let mut removed = 0;
    let mut at_end: BTreeMap<Block, Vec<Option<Value>>> = BTreeMap::new();
    let unreachable = layout.iter().copied().filter(|block| !domtree.is_reachable(*block));
    for block in order.iter().copied().chain(unreachable) {
        let mut current = match domtree.idom(block) {
            Some(dominator) if domtree.is_reachable(block) => at_end[&dominator].clone(),
            _ => initial.clone(),
        };
        for &variable in parameters.get(&block).into_iter().flatten() {
            current[variable] = Some(parameter_value[&(block, variable)]);
        }
        let instructions: Vec<Inst> = func.layout.block_insts(block).collect();
        for inst in instructions {
            let access = accesses.get(&inst).filter(|access| promoted.contains(&access.slot));
            if let Some(access) = access {
                let variable = variable_at(access).expect("every access of a promoted slot has a variable");
                if access.store {
                    let InstructionData::Store { args: [value, _], .. } = func.dfg.insts[inst] else {
                        unreachable!("a store access is a store")
                    };
                    current[variable] = Some(func.dfg.resolve_aliases(value));
                } else {
                    let result = func.dfg.first_result(inst);
                    let value = current[variable].expect("a read with no reaching write has a zero");
                    func.dfg.clear_results(inst);
                    func.dfg.change_to_alias(result, value);
                }
                func.layout.remove_inst(inst);
                removed += 1;
                continue;
            }
            let removed_address = matches!(
                func.dfg.insts[inst],
                InstructionData::StackAddr { stack_slot, .. } if promoted.contains(&stack_slot)
            );
            if removed_address {
                func.layout.remove_inst(inst);
                continue;
            }
            let dfg = &mut func.dfg;
            for call in dfg.insts[inst].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables) {
                let target = call.block(&dfg.value_lists);
                for &variable in parameters.get(&target).into_iter().flatten() {
                    let value = current[variable].expect("a live variable has a value on every edge");
                    call.append_argument(value, &mut dfg.value_lists);
                }
            }
        }
        at_end.insert(block, current);
    }

    drop_slots(func, &promoted);
    Promoted { slots: promoted.len(), accesses: removed }
}

/// Every plain access through a slot address, the pieces of each slot by offset, and the slots that cannot be promoted.
fn survey(func: &Function) -> (BTreeMap<Inst, Access>, Pieces, BTreeSet<StackSlot>) {
    let mut address_of: BTreeMap<Value, (StackSlot, i64)> = BTreeMap::new();
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            if let InstructionData::StackAddr { stack_slot, offset, .. } = func.dfg.insts[inst] {
                address_of.insert(func.dfg.first_result(inst), (stack_slot, i64::from(offset)));
            }
        }
    }

    let mut accesses = BTreeMap::new();
    let mut pieces: Pieces = BTreeMap::new();
    let mut escaped = BTreeSet::new();
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            let plain = plain_access(func, inst);
            let through_slot = plain.and_then(|(address, offset, ty, store)| {
                let (slot, base) = *address_of.get(&func.dfg.resolve_aliases(address))?;
                Some((slot, base + offset, ty, store))
            });
            if let Some((slot, offset, ty, store)) = through_slot {
                let size = i64::from(func.sized_stack_slots[slot].size);
                let inside = offset >= 0 && offset + i64::from(ty.bytes()) <= size;
                let known = pieces.entry(slot).or_default().insert(offset, ty);
                let same_type = known.is_none_or(|known| known == ty);
                let little_endian = func.dfg.insts[inst]
                    .memflags_data(&func.dfg)
                    .is_none_or(|flags| flags.explicit_endianness() != Some(Endianness::Big));
                let fits = inside && same_type && little_endian && promotable(ty);
                if !fits {
                    escaped.insert(slot);
                }
                accesses.insert(inst, Access { slot, offset, store });
            }
            // Any use of a slot address other than as the address operand of a plain access lets the slot escape.
            let address_operand = through_slot.and(plain).map(|(address, ..)| func.dfg.resolve_aliases(address));
            let mut operands: Vec<Value> =
                func.dfg.inst_values(inst).map(|value| func.dfg.resolve_aliases(value)).collect();
            if let Some(position) = address_operand.and_then(|address| operands.iter().rposition(|&v| v == address)) {
                operands.remove(position);
            }
            for operand in operands {
                if let Some(&(slot, _)) = address_of.get(&operand) {
                    escaped.insert(slot);
                }
            }
        }
    }
    for (slot, by_offset) in &pieces {
        let mut end = 0i64;
        for (&offset, ty) in by_offset {
            if offset < end {
                escaped.insert(*slot);
            }
            end = offset + i64::from(ty.bytes());
        }
    }
    (accesses, pieces, escaped)
}

/// The address, offset, type and direction of a plain `load` or `store`.
fn plain_access(func: &Function, inst: Inst) -> Option<(Value, i64, Type, bool)> {
    match func.dfg.insts[inst] {
        InstructionData::Load { opcode: Opcode::Load, arg, offset, .. } => {
            Some((arg, i64::from(offset), func.dfg.value_type(func.dfg.first_result(inst)), false))
        }
        InstructionData::Store { opcode: Opcode::Store, args: [value, address], offset, .. } => {
            Some((address, i64::from(offset), func.dfg.value_type(value), true))
        }
        _ => None,
    }
}

/// Integers of at most 64 bits, `f32`, `f64`, and 128-bit vectors (a `v128` local).
fn promotable(ty: Type) -> bool {
    let integer = ty.is_int() && ty.bits() <= 64;
    let float = ty == types::F32 || ty == types::F64;
    let vector = ty.is_vector() && ty.bits() == 128;
    integer || float || vector
}

/// The slots some instruction names.
fn named_slots(func: &Function) -> BTreeSet<StackSlot> {
    let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
    instructions.filter_map(|inst| func.dfg.insts[inst].stack_slot()).collect()
}

/// Whether two branch instructions use one jump table.
fn shares_a_jump_table(func: &Function) -> bool {
    let mut seen: BTreeSet<JumpTable> = BTreeSet::new();
    let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
    let tables = instructions.filter_map(|inst| match func.dfg.insts[inst] {
        InstructionData::BranchTable { table, .. } => Some(table),
        _ => None,
    });
    let mut shared = false;
    for table in tables {
        shared |= !seen.insert(table);
    }
    shared
}

/// Live-in variables per reachable block: read before written there, or live out and not written; to a fixed point.
fn liveness(
    domtree: &DominatorTree,
    cfg: &ControlFlowGraph,
    written: &BTreeMap<Block, BTreeSet<usize>>,
    exposed: &BTreeMap<Block, BTreeSet<usize>>,
) -> BTreeMap<Block, BTreeSet<usize>> {
    let mut live_in: BTreeMap<Block, BTreeSet<usize>> = BTreeMap::new();
    let mut changed = true;
    while changed {
        changed = false;
        for &block in domtree.cfg_postorder() {
            let mut live = exposed[&block].clone();
            for successor in cfg.succ_iter(block) {
                let through = live_in.get(&successor).into_iter().flatten().filter(|v| !written[&block].contains(v));
                live.extend(through);
            }
            let before = live_in.get(&block).map_or(0, BTreeSet::len);
            changed |= live.len() != before;
            live_in.insert(block, live);
        }
    }
    live_in
}

/// The dominance frontier of each reachable block.
fn dominance_frontiers(
    order: &[Block],
    cfg: &ControlFlowGraph,
    domtree: &DominatorTree,
) -> BTreeMap<Block, BTreeSet<Block>> {
    let mut frontier: BTreeMap<Block, BTreeSet<Block>> = BTreeMap::new();
    for &block in order {
        let predecessors: Vec<Block> =
            cfg.pred_iter(block).map(|predecessor| predecessor.block).filter(|p| domtree.is_reachable(*p)).collect();
        let Some(dominator) = domtree.idom(block) else {
            continue;
        };
        if predecessors.len() < 2 {
            continue;
        }
        for predecessor in predecessors {
            let mut runner = predecessor;
            while runner != dominator {
                frontier.entry(runner).or_default().insert(block);
                let Some(up) = domtree.idom(runner) else {
                    break;
                };
                runner = up;
            }
        }
    }
    frontier
}

/// A zero of the type, written at the cursor.
fn zero(cursor: &mut FuncCursor<'_>, ty: Type) -> Value {
    match ty {
        types::F32 => cursor.ins().f32const(0.0),
        types::F64 => cursor.ins().f64const(0.0),
        _ if ty.is_vector() => {
            let bytes = cursor.func.dfg.constants.insert(ConstantData::from(vec![0; 16]));
            cursor.ins().vconst(ty, bytes)
        }
        _ => cursor.ins().iconst(ty, 0),
    }
}

/// Takes the promoted slots out of the function and renumbers the rest.
fn drop_slots(func: &mut Function, promoted: &BTreeSet<StackSlot>) {
    let mut renumbered: BTreeMap<StackSlot, StackSlot> = BTreeMap::new();
    let mut kept = PrimaryMap::new();
    for (slot, data) in func.sized_stack_slots.iter() {
        if !promoted.contains(&slot) {
            renumbered.insert(slot, kept.push(data.clone()));
        }
    }
    func.sized_stack_slots = kept;
    let instructions: Vec<Inst> = func.layout.blocks().flat_map(|block| func.layout.block_insts(block)).collect();
    for inst in instructions {
        if let InstructionData::StackAddr { stack_slot, .. } = &mut func.dfg.insts[inst] {
            *stack_slot = renumbered[stack_slot];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_codegen::settings;

    fn parse(text: &str) -> Function {
        cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
    }

    fn verified(func: &Function) {
        cranelift_codegen::verify_function(func, &settings::Flags::new(settings::builder())).unwrap();
    }

    /// The loads and stores left in the function.
    fn memory_accesses(func: &Function) -> usize {
        let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
        instructions
            .filter(|&inst| func.dfg.insts[inst].opcode().can_load() || func.dfg.insts[inst].opcode().can_store())
            .count()
    }

    /// Promotes and verifies; returns what the pass did and the accesses it left.
    fn promoted(text: &str) -> (Promoted, usize, Function) {
        let mut func = parse(text);
        let promoted = promote(&mut func);
        verified(&func);
        (promoted, memory_accesses(&func), func)
    }

    #[test]
    fn a_slot_written_on_two_paths_is_read_through_a_join_parameter() {
        let (promoted, left, func) = promoted(
            "function u0:0(i32, i32) -> i32 system_v {
                ss0 = explicit_slot 4, align = 4
            block0(v0: i32, v1: i32):
                brif v0, block1, block2
            block1:
                v2 = stack_addr.i32 ss0
                store notrap v1, v2
                jump block3
            block2:
                v3 = iconst.i32 7
                v4 = stack_addr.i32 ss0
                store notrap v3, v4
                jump block3
            block3:
                v5 = stack_addr.i32 ss0
                v6 = load.i32 notrap v5
                return v6
            }",
        );
        assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (1, 0, 0));
        let join = func.layout.blocks().last().unwrap();
        let returned = func.dfg.resolve_aliases(func.dfg.inst_args(func.layout.last_inst(join).unwrap())[0]);
        assert_eq!(func.dfg.block_params(join), &[returned]);
    }

    /// Would catch a vector piece left in memory, or read before any write as a scalar zero the verifier refuses.
    #[test]
    fn a_vector_slot_becomes_a_value_and_reads_a_vector_zero_where_unwritten() {
        let (promoted, left, func) = promoted(
            "function u0:0(i32, i8x16) -> i8x16 system_v {
                ss0 = explicit_slot 16, align = 16
            block0(v0: i32, v1: i8x16):
                brif v0, block1, block2
            block1:
                v2 = stack_addr.i32 ss0
                store notrap v1, v2
                jump block2
            block2:
                v3 = stack_addr.i32 ss0
                v4 = load.i8x16 notrap v3
                return v4
            }",
        );
        assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (1, 0, 0));
        let entry = func.layout.entry_block().unwrap();
        let first = func.layout.first_inst(entry).unwrap();
        assert_eq!(func.dfg.insts[first].opcode(), Opcode::Vconst);
    }

    #[test]
    fn a_slot_whose_address_reaches_a_call_stays_in_memory() {
        let (promoted, left, _) = promoted(
            "function u0:0(i32) -> i32 system_v {
                ss0 = explicit_slot 4, align = 4
                sig0 = (i32) system_v
                fn0 = colocated u0:1 sig0
            block0(v0: i32):
                v1 = stack_addr.i32 ss0
                store notrap v0, v1
                call fn0(v1)
                v2 = load.i32 notrap v1
                return v2
            }",
        );
        assert_eq!((promoted.slots, left), (0, 2));
    }

    #[test]
    fn an_access_past_the_end_of_its_slot_keeps_the_slot() {
        let (promoted, left, _) = promoted(
            "function u0:0(i32) -> i32 system_v {
                ss0 = explicit_slot 4, align = 4
            block0(v0: i32):
                v1 = stack_addr.i32 ss0
                store notrap v0, v1+4
                v2 = load.i32 notrap v1
                return v2
            }",
        );
        assert_eq!((promoted.slots, left), (0, 2));
    }

    #[test]
    fn overlapping_accesses_keep_the_slot() {
        let (promoted, left, _) = promoted(
            "function u0:0(i64) -> i32 system_v {
                ss0 = explicit_slot 8, align = 8
            block0(v0: i64):
                v1 = stack_addr.i32 ss0
                store notrap v0, v1
                v2 = load.i32 notrap v1+4
                return v2
            }",
        );
        assert_eq!((promoted.slots, left), (0, 2));
    }

    #[test]
    fn a_value_reaches_a_join_through_an_exception_edge() {
        let (promoted, left, _) = promoted(
            "function u0:0(i32) -> i32 system_v {
                ss0 = explicit_slot 4, align = 4
                sig0 = (i32) -> i32 system_v
                fn0 = colocated u0:1 sig0
            block0(v0: i32):
                v1 = stack_addr.i32 ss0
                store notrap v0, v1
                jump block1
            block1:
                v2 = stack_addr.i32 ss0
                v3 = load.i32 notrap v2
                v4 = iconst.i32 1
                v5 = iadd v3, v4
                store notrap v5, v2
                try_call fn0(v5), sig0, block2(ret0), [ default: block1() ]
            block2(v6: i32):
                return v6
            }",
        );
        assert_eq!((promoted.slots, left), (1, 0));
    }
}
