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
//! explicit big-endian order. Each such piece of the slot becomes one variable.
//!
//! A 128-bit vector access is the exception to the overlap rule. Its 16 bytes become one vector piece, of the type
//! of the first vector access there in layout order, and the other accesses inside them become views of it: another
//! 128-bit vector type at the same offset is a `bitcast`, and a scalar at a multiple of its own size is a lane,
//! `extractlane` when read and `insertlane` into the piece's value when written. rustc_codegen_cranelift writes this
//! mix when a function with simd128 holds a vector and calls a helper without it, such as `v128::as_i8x16`, that
//! moves the same 16 bytes as two `i64` halves: once that helper is inlined, its halves become `i64x2` lanes. Only a
//! slot that the function already accesses as a vector gets a vector piece, so the pass writes vector instructions
//! only into a function that has some, and a function without simd128 code is unchanged.
//!
//! Block parameters go at the iterated dominance frontier of its stores where it is live (pruned SSA), and values are
//! renamed down the dominator tree. A read with no reaching write reads zero: the slot held whatever the shadow stack
//! held, and reading memory that was never written is undefined behaviour in Rust. A lane write reads its piece, so
//! the lanes it leaves keep their values. A slot that no instruction names at all goes too, so a function whose slots
//! all go has no frame.
//!
//! The function is left as it is when two branch instructions share one jump table (an argument added through one
//! would reach the other) or when a piece would need a parameter on the entry block.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::PrimaryMap;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{
    Block, ConstantData, Endianness, Function, Inst, InstBuilder, InstructionData, JumpTable, MemFlagsData, Opcode,
    StackSlot, Type, Value, ValueDef, types,
};
use std::collections::{BTreeMap, BTreeSet};

/// The bytes of a vector piece.
const VECTOR_BYTES: i64 = 16;

/// The most `insertlane`s a chain is followed through: as many as a 128-bit vector has lanes.
const LANE_WALK: usize = 16;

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
    /// The offset of the piece the access reads or writes, which is its own offset unless it is a lane.
    piece: i64,
    view: View,
    store: bool,
}

/// How an access sees its piece.
#[derive(Clone, Copy)]
enum View {
    /// As the piece's own type.
    Whole,
    /// As another 128-bit vector type: the same bytes, bitcast.
    Cast,
    /// As lane `index` of the vector piece's bytes seen as `lanes`: a scalar inside a vector piece.
    Lane { lanes: Type, index: u8 },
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

    let (accesses, pieces, escaped, derived_addresses) = survey(func);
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
    let variable_at = |access: &Access| variable_of.get(&(access.slot, access.piece)).copied();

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
            let access = accesses[&inst];
            // A lane write keeps the rest of its piece, so it reads the piece too.
            let partial = matches!(access.view, View::Lane { .. });
            let reads_first = !access.store || partial;
            if reads_first && !writes.contains(&variable) {
                reads.insert(variable);
            }
            if access.store {
                writes.insert(variable);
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
                let piece_type = variable_types[variable];
                if access.store {
                    let InstructionData::Store { args: [value, _], .. } = func.dfg.insts[inst] else {
                        unreachable!("a store access is a store")
                    };
                    let value = func.dfg.resolve_aliases(value);
                    let mut cursor = FuncCursor::new(func).at_inst(inst);
                    let written = match access.view {
                        View::Whole => value,
                        View::Cast => cast(&mut cursor, piece_type, value),
                        View::Lane { lanes, index } => {
                            let held = current[variable].expect("a lane write reads its piece, which has a zero");
                            let held = cast(&mut cursor, lanes, held);
                            let replaced = cursor.ins().insertlane(held, value, index);
                            let whole = copied_whole(cursor.func, replaced).unwrap_or(replaced);
                            cast(&mut cursor, piece_type, whole)
                        }
                    };
                    current[variable] = Some(written);
                } else {
                    let result = func.dfg.first_result(inst);
                    let result_type = func.dfg.value_type(result);
                    let held = current[variable].expect("a read with no reaching write has a zero");
                    let mut cursor = FuncCursor::new(func).at_inst(inst);
                    let read = match access.view {
                        View::Whole => held,
                        View::Cast => cast(&mut cursor, result_type, held),
                        View::Lane { lanes, index } => {
                            let held = cast(&mut cursor, lanes, held);
                            read_lane(&mut cursor, held, index)
                        }
                    };
                    func.dfg.clear_results(inst);
                    func.dfg.change_to_alias(result, read);
                }
                func.layout.remove_inst(inst);
                removed += 1;
                continue;
            }
            let removed_address = matches!(
                func.dfg.insts[inst],
                InstructionData::StackAddr { stack_slot, .. } if promoted.contains(&stack_slot)
            ) || derived_addresses.get(&inst).is_some_and(|slot| promoted.contains(slot));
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
fn survey(func: &Function) -> (BTreeMap<Inst, Access>, Pieces, BTreeSet<StackSlot>, BTreeMap<Inst, StackSlot>) {
    let mut address_of: BTreeMap<Value, (StackSlot, i64)> = BTreeMap::new();
    let mut derived_addresses: BTreeMap<Inst, StackSlot> = BTreeMap::new();
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            if let InstructionData::StackAddr { stack_slot, offset, .. } = func.dfg.insts[inst] {
                address_of.insert(func.dfg.first_result(inst), (stack_slot, i64::from(offset)));
            }
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for block in func.layout.blocks() {
            for inst in func.layout.block_insts(block) {
                if derived_addresses.contains_key(&inst) {
                    continue;
                }
                let InstructionData::Binary { opcode: Opcode::Iadd, args } = func.dfg.insts[inst] else {
                    continue;
                };
                let a = func.dfg.resolve_aliases(args[0]);
                let b = func.dfg.resolve_aliases(args[1]);
                let projected = if let Some(&(slot, base)) = address_of.get(&a)
                    && let Some(delta) = const_int(func, b)
                {
                    Some((slot, base, delta))
                } else if let Some(&(slot, base)) = address_of.get(&b)
                    && let Some(delta) = const_int(func, a)
                {
                    Some((slot, base, delta))
                } else {
                    None
                };
                if let Some((slot, base, delta)) = projected {
                    let size = i64::from(func.sized_stack_slots[slot].size);
                    if delta >= 0
                        && let Some(offset) = base.checked_add(delta)
                        && offset <= size
                    {
                        address_of.insert(func.dfg.first_result(inst), (slot, offset));
                        derived_addresses.insert(inst, slot);
                        changed = true;
                    }
                }
            }
        }
    }

    // Every access in layout order, and the vector pieces: the first 128-bit vector type accessed at each offset.
    let mut found: Vec<(Inst, StackSlot, i64, Type, bool)> = Vec::new();
    let mut vectors: Pieces = BTreeMap::new();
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
                let little_endian = func.dfg.insts[inst]
                    .memflags_data(&func.dfg)
                    .is_none_or(|flags| flags.explicit_endianness() != Some(Endianness::Big));
                let fits = inside && little_endian && promotable(ty);
                if !fits {
                    escaped.insert(slot);
                }
                let vector = ty.is_vector() && ty.bits() == 128;
                if vector {
                    vectors.entry(slot).or_default().entry(offset).or_insert(ty);
                }
                found.push((inst, slot, offset, ty, store));
            }
            // Any use of a slot address other than as the address operand of a plain access or a constant-offset
            // projection lets the slot escape.
            if !derived_addresses.contains_key(&inst) {
                let address_operand = through_slot.and(plain).map(|(address, ..)| func.dfg.resolve_aliases(address));
                let mut operands: Vec<Value> =
                    func.dfg.inst_values(inst).map(|value| func.dfg.resolve_aliases(value)).collect();
                if let Some(position) = address_operand.and_then(|address| operands.iter().rposition(|&v| v == address))
                {
                    operands.remove(position);
                }
                for operand in operands {
                    if let Some(&(slot, _)) = address_of.get(&operand) {
                        escaped.insert(slot);
                    }
                }
            }
        }
    }

    // Each access as a view of its piece: a vector piece it lies in, or a piece of its own.
    let mut accesses = BTreeMap::new();
    let mut pieces: Pieces = vectors.clone();
    for (inst, slot, offset, ty, store) in found {
        let within = vectors.get(&slot).and_then(|by_offset| by_offset.range(..=offset).next_back());
        let within = within.filter(|&(&start, _)| offset < start + VECTOR_BYTES);
        let (piece, view) = match within {
            Some((&start, &vector)) => match view_of(vector, offset - start, ty) {
                Some(view) => (start, view),
                None => {
                    escaped.insert(slot);
                    (offset, View::Whole)
                }
            },
            None => {
                let known = pieces.entry(slot).or_default().insert(offset, ty);
                let same_type = known.is_none_or(|known| known == ty);
                if !same_type {
                    escaped.insert(slot);
                }
                (offset, View::Whole)
            }
        };
        accesses.insert(inst, Access { slot, piece, view, store });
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
    (accesses, pieces, escaped, derived_addresses)
}

fn const_int(func: &Function, value: Value) -> Option<i64> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
        _ => None,
    }
}

/// How an access of `ty` at `at` bytes into a vector piece of type `vector` sees it: the whole piece at its start,
/// a cast for another vector type there, or a lane for a scalar at a multiple of its own size. Nothing for any other
/// access, which overlaps the piece.
fn view_of(vector: Type, at: i64, ty: Type) -> Option<View> {
    let bytes = i64::from(ty.bytes());
    if ty.is_vector() {
        let at_start = at == 0;
        let view = if ty == vector {
            View::Whole
        } else {
            View::Cast
        };
        return at_start.then_some(view);
    }
    let aligned = at % bytes == 0;
    let lanes = ty.by(u32::try_from(VECTOR_BYTES / bytes).ok()?)?;
    let index = u8::try_from(at / bytes).ok()?;
    aligned.then_some(View::Lane { lanes, index })
}

/// The value as `ty`: itself, the value a `bitcast` made it from when that has the type, or a little-endian `bitcast`
/// of its bytes written at the cursor.
fn cast(cursor: &mut FuncCursor<'_>, ty: Type, value: Value) -> Value {
    let value = cursor.func.dfg.resolve_aliases(value);
    if cursor.func.dfg.value_type(value) == ty {
        return value;
    }
    let origin = cast_operand(cursor.func, value).filter(|&origin| cursor.func.dfg.value_type(origin) == ty);
    if let Some(origin) = origin {
        return origin;
    }
    cursor.ins().bitcast(ty, MemFlagsData::new().with_endianness(Endianness::Little), value)
}

/// Lane `index` of a vector value: what the outermost `insertlane` of that lane in the chain that makes the value
/// wrote, or an `extractlane` written at the cursor from below the chain's writes of other lanes.
fn read_lane(cursor: &mut FuncCursor<'_>, held: Value, index: u8) -> Value {
    let mut at = held;
    for _ in 0..LANE_WALK {
        let Some((base, lane, written)) = insertion(cursor.func, at) else {
            break;
        };
        if written == index {
            return lane;
        }
        at = base;
    }
    cursor.ins().extractlane(at, index)
}

/// The vector a chain of `insertlane`s that ends in `value` copies whole: when its outermost writes of the lanes cover
/// every lane, and each is that lane of one vector read with `extractlane`, that vector, as the value's type.
fn copied_whole(func: &Function, value: Value) -> Option<Value> {
    let ty = func.dfg.value_type(value);
    let mut covered: u32 = 0;
    let mut source: Option<(Value, Value)> = None;
    let mut at = value;
    for _ in 0..LANE_WALK {
        let (base, lane, index) = insertion(func, at)?;
        let bit = 1u32 << index;
        let outermost = covered & bit == 0;
        if outermost {
            let (from, from_index) = extraction(func, lane)?;
            let origin = uncast(func, from);
            let same_lane = from_index == index && func.dfg.value_type(from) == ty;
            let same_source = source.is_none_or(|(known, _)| known == origin);
            let copies = same_lane && same_source;
            if !copies {
                return None;
            }
            source = Some((origin, from));
            covered |= bit;
        }
        let whole = covered.count_ones() == ty.lane_count();
        if whole {
            return source.map(|(_, from)| from);
        }
        at = base;
    }
    None
}

/// The operand of the `bitcast` that makes the value, when one that keeps the little-endian order of the bytes does.
fn cast_operand(func: &Function, value: Value) -> Option<Value> {
    let ValueDef::Result(inst, _) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    let InstructionData::LoadNoOffset { opcode: Opcode::Bitcast, arg, .. } = func.dfg.insts[inst] else {
        return None;
    };
    let little_endian = func.dfg.insts[inst]
        .memflags_data(&func.dfg)
        .is_none_or(|flags| flags.explicit_endianness() != Some(Endianness::Big));
    little_endian.then(|| func.dfg.resolve_aliases(arg))
}

/// The value under any `bitcast`s.
fn uncast(func: &Function, value: Value) -> Value {
    let mut value = func.dfg.resolve_aliases(value);
    while let Some(operand) = cast_operand(func, value) {
        value = operand;
    }
    value
}

/// The vector, lane value and lane of the `insertlane` that makes the value, when one does.
fn insertion(func: &Function, value: Value) -> Option<(Value, Value, u8)> {
    let ValueDef::Result(inst, _) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    let InstructionData::TernaryImm8 { opcode: Opcode::Insertlane, args: [base, lane], imm } = func.dfg.insts[inst]
    else {
        return None;
    };
    Some((func.dfg.resolve_aliases(base), func.dfg.resolve_aliases(lane), imm))
}

/// The vector and lane of the `extractlane` that makes the value, when one does.
fn extraction(func: &Function, value: Value) -> Option<(Value, u8)> {
    let ValueDef::Result(inst, _) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    let InstructionData::BinaryImm8 { opcode: Opcode::Extractlane, arg, imm } = func.dfg.insts[inst] else {
        return None;
    };
    Some((func.dfg.resolve_aliases(arg), imm))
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

    /// The instruction that makes the value, under any `bitcast`s.
    fn maker(func: &Function, value: Value) -> Inst {
        let ValueDef::Result(inst, _) = func.dfg.value_def(uncast(func, value)) else {
            panic!("{value} is not an instruction's result")
        };
        inst
    }

    /// Each lane a chain of `insertlane`s writes, outermost first, paired with the lane of `source` it copies through
    /// an `extractlane`; and the opcode the chain starts from.
    fn lane_copies(func: &Function, value: Value, source: Value) -> (Vec<(u8, u8)>, Opcode) {
        let mut copies = Vec::new();
        let mut inst = maker(func, value);
        while let InstructionData::TernaryImm8 { opcode: Opcode::Insertlane, args: [rest, lane], imm } =
            func.dfg.insts[inst]
        {
            let read = maker(func, lane);
            let InstructionData::BinaryImm8 { opcode: Opcode::Extractlane, arg, imm: from } = func.dfg.insts[read]
            else {
                panic!("lane {imm} is not copied from a lane")
            };
            assert_eq!(uncast(func, arg), source);
            copies.push((imm, from));
            inst = maker(func, rest);
        }
        (copies, func.dfg.insts[inst].opcode())
    }

    /// The function `v128::as_i8x16` becomes once inlined: a vector stored, read back as two `i64` halves, and the
    /// halves written to a second slot that is read as a vector.
    fn halves_moved(first: &str, second: &str) -> String {
        format!(
            "function u0:0(i8x16) -> i8x16 system_v {{
                ss0 = explicit_slot 16, align = 16
                ss1 = explicit_slot 16, align = 16
            block0(v0: i8x16):
                v1 = stack_addr.i32 ss0
                store notrap v0, v1
                v2 = load.i64 notrap aligned v1
                v3 = load.i64 notrap aligned v1+8
                v4 = stack_addr.i32 ss1
                store notrap aligned {first}, v4
                store notrap aligned {second}, v4+8
                v5 = load.i8x16 notrap v4
                return v5
            }}"
        )
    }

    /// Would catch the move left in memory, or left as lane reads and writes where the vector itself is copied, or a
    /// lane write that does not read the rest of its piece (the second slot's first write has no zero to start from).
    #[test]
    fn a_vector_moved_as_two_i64_halves_is_the_vector_itself() {
        let (promoted, left, func) = promoted(&halves_moved("v2", "v3"));
        assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (2, 0, 0));
        let entry = func.layout.entry_block().unwrap();
        let returned = func.dfg.inst_args(func.layout.last_inst(entry).unwrap())[0];
        assert_eq!(func.dfg.resolve_aliases(returned), func.dfg.block_params(entry)[0]);
    }

    /// Would catch a half written to or read from the wrong lane, or halves taken for a copy of the whole vector when
    /// they are swapped.
    #[test]
    fn swapped_i64_halves_of_a_vector_land_in_the_lanes_written() {
        let (promoted, left, func) = promoted(&halves_moved("v3", "v2"));
        assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (2, 0, 0));
        let entry = func.layout.entry_block().unwrap();
        let source = func.dfg.block_params(entry)[0];
        let returned = func.dfg.inst_args(func.layout.last_inst(entry).unwrap())[0];
        assert_eq!(lane_copies(&func, returned, source), (vec![(1, 0), (0, 1)], Opcode::Vconst));
    }

    /// Would catch a lane read after a lane write taken from the wrong lane, or from memory.
    #[test]
    fn a_lane_read_after_a_lane_write_is_the_value_written_and_other_lanes_are_the_vectors() {
        let (promoted, left, func) = promoted(
            "function u0:0(i8x16, i64) -> i64, i64 system_v {
                ss0 = explicit_slot 16, align = 16
            block0(v0: i8x16, v1: i64):
                v2 = stack_addr.i32 ss0
                store notrap v0, v2
                store notrap aligned v1, v2+8
                v3 = load.i64 notrap aligned v2+8
                v4 = load.i64 notrap aligned v2
                return v3, v4
            }",
        );
        assert_eq!((promoted.slots, left), (1, 0));
        let entry = func.layout.entry_block().unwrap();
        let [vector, written] = func.dfg.block_params(entry) else {
            panic!("two parameters")
        };
        let returned = func.dfg.inst_args(func.layout.last_inst(entry).unwrap());
        assert_eq!(func.dfg.resolve_aliases(returned[0]), *written);
        let (from, lane) = extraction(&func, returned[1]).unwrap();
        assert_eq!((uncast(&func, from), lane), (*vector, 0));
    }

    /// Would catch a scalar that straddles two lanes of a vector piece read as the lane it starts in.
    #[test]
    fn a_scalar_across_two_lanes_of_a_vector_keeps_the_slot() {
        let (promoted, left, _) = promoted(
            "function u0:0(i8x16) -> i64 system_v {
                ss0 = explicit_slot 16, align = 16
            block0(v0: i8x16):
                v1 = stack_addr.i32 ss0
                store notrap v0, v1
                v2 = load.i64 notrap aligned v1+4
                return v2
            }",
        );
        assert_eq!((promoted.slots, left), (0, 2));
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

    #[test]
    fn chained_iadd_field_projections_promote_the_slot() {
        let (promoted, left, func) = promoted(
            "function u0:0(i32, i64) -> i64 system_v {
                ss0 = explicit_slot 32, align = 8
            block0(v0: i32, v1: i64):
                v2 = stack_addr.i32 ss0
                store notrap v0, v2
                v3 = iconst.i32 16
                v4 = iadd v2, v3
                v5 = iconst.i32 8
                v6 = iadd v4, v5
                store notrap v1, v6
                v7 = load.i64 notrap v6
                return v7
            }",
        );
        assert_eq!((promoted.slots, left, func.sized_stack_slots.len()), (1, 0, 0));
    }

    #[test]
    fn escaped_iadd_projection_keeps_the_slot() {
        let (promoted, left, _) = promoted(
            "function u0:0(i32) -> i32 system_v {
                ss0 = explicit_slot 16, align = 4
                sig0 = (i32) system_v
                fn0 = colocated u0:1 sig0
            block0(v0: i32):
                v1 = stack_addr.i32 ss0
                v2 = iconst.i32 8
                v3 = iadd v1, v2
                store notrap v0, v3
                call fn0(v3)
                v4 = load.i32 notrap v3
                return v4
            }",
        );
        assert_eq!((promoted.slots, left), (0, 2));
    }
}
