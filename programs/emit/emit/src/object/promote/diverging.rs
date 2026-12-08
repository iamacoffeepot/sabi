//! Slots whose address goes only to calls that never return: the two sides of an `assert_eq!`, the payload of an
//! `unwrap`, the arguments of a `panic!`.
//!
//! Such a slot is in memory on the hot path only so that the cold block can pass its address. [`redirect`] gives
//! each of those calls a copy: just before the call it copies the slot into a fresh slot with the chunk loads and
//! stores the survey reads as a copy, and passes the fresh slot's address in place of the slot's. The slot's
//! address is then in no call, so the pass takes it like any other, and the copy becomes one store a piece into
//! the fresh slot, in the block that panics.
//!
//! Sound because nothing of this function runs after such a call: the callee reads the same bytes at an address
//! nothing else holds, and what it writes there nobody reads. A call that never returns is a plain `call` that a
//! `trap` follows at once. A `try_call` is not one: its exception edge runs this function's cleanup, which may
//! read the slot. If the pass then refuses the slot for another reason, the cost is one copy on a path that
//! panics.
//!
//! A slot the function touches only in the blocks of those calls is left alone unless the unit asks for it
//! ([`Cold`]): the argument of a `panic!` is built and passed in one cold block, and copying it makes the whole
//! pass run over a function it otherwise skips. Over jaq such slots are twelve thirteenths of what the part adds
//! to this program's work, for about half of the little it returns.

use super::survey::{End, Survey};
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::{Block, Function, Inst, InstBuilder, MemFlagsData, Opcode, StackSlot, Type, Value, types};
use std::collections::{BTreeMap, BTreeSet};

/// What is done with a slot the function touches only in the blocks of the calls that never return.
#[derive(Clone, Copy)]
pub(super) enum Cold {
    /// Copied like any other, so that it goes.
    Copied,
    /// Left in memory.
    Left,
}

/// The longest slot that is copied for a call that never returns: the copy is code in every block that panics.
const MOST_BYTES: u32 = 128;

/// Gives every call that never returns a copy of each slot only such calls take the address of, reading the
/// function through `survey`, the pass's own survey of it; `cold` says what becomes of a slot touched only where
/// those calls are. Returns how many slots were copied; the function is unchanged when it is zero, and the survey
/// is of another function when it is not.
pub(super) fn redirect(func: &mut Function, survey: &Survey, cold: Cold) -> usize {
    let calls = never_returning(func, survey);
    if calls.is_empty() {
        return 0;
    }

    let slots = taken_only_by(func, survey, &calls, cold);
    if slots.is_empty() {
        return 0;
    }

    for &call in &calls {
        let mut copies: BTreeMap<StackSlot, StackSlot> = BTreeMap::new();
        let arguments = func.dfg.inst_args(call).to_vec();
        for (position, argument) in arguments.into_iter().enumerate() {
            let Some(&place) = survey.address.get(&func.dfg.resolve_aliases(argument)) else {
                continue;
            };
            if !slots.contains(&place.slot) {
                continue;
            }
            let pointer = func.dfg.value_type(argument);
            let fresh = match copies.get(&place.slot) {
                Some(&fresh) => fresh,
                None => copy_before(func, call, place.slot, pointer),
            };
            copies.insert(place.slot, fresh);
            let distance = i32::try_from(place.offset).expect("an address the survey kept lies inside its slot");
            let address = FuncCursor::new(func).at_inst(call).ins().stack_addr(pointer, fresh, distance);
            func.dfg.inst_args_mut(call)[position] = address;
        }
    }
    slots.len()
}

/// The plain calls a `trap` follows at once that have an argument made by a `stack_addr`, in layout order: the
/// only calls [`redirect`] can do anything for. Each keeps a slot in the frame, so the survey's record of what
/// keeps a slot names them all and the function is not walked again.
fn never_returning(func: &Function, survey: &Survey) -> Vec<Inst> {
    let mut seen: BTreeSet<Inst> = BTreeSet::new();
    let mut calls = Vec::new();
    for &(_, inst) in &survey.because {
        if func.dfg.insts[inst].opcode() != Opcode::Call {
            continue;
        }
        if !seen.insert(inst) {
            continue;
        }
        let trap_follows =
            func.layout.next_inst(inst).is_some_and(|next| func.dfg.insts[next].opcode() == Opcode::Trap);
        let takes_a_slot = func.dfg.inst_args(inst).iter().any(|&argument| made_by_stack_addr(func, argument));
        if trap_follows && takes_a_slot {
            calls.push(inst);
        }
    }
    calls
}

fn made_by_stack_addr(func: &Function, value: Value) -> bool {
    let maker = func.dfg.value_def(func.dfg.resolve_aliases(value)).inst();
    maker.is_some_and(|inst| func.dfg.insts[inst].opcode() == Opcode::StackAddr)
}

/// The slots whose address leaves the frame only as an argument of one of `calls`, each such argument made by a
/// `stack_addr`; with `cold` left, only those the function also reads or writes in a block none of `calls` is in.
fn taken_only_by(func: &Function, survey: &Survey, calls: &[Inst], cold: Cold) -> BTreeSet<StackSlot> {
    let calls: BTreeSet<Inst> = calls.iter().copied().collect();
    let mut taken: BTreeSet<StackSlot> = BTreeSet::new();
    let mut kept: BTreeSet<StackSlot> = BTreeSet::new();
    for &(slot, by) in &survey.because {
        let short = func.sized_stack_slots[slot].size <= MOST_BYTES;
        if calls.contains(&by) && short {
            taken.insert(slot);
        } else {
            kept.insert(slot);
        }
    }
    for &call in &calls {
        for &argument in func.dfg.inst_args(call) {
            let place = survey.address.get(&func.dfg.resolve_aliases(argument));
            if let Some(place) = place
                && !made_by_stack_addr(func, argument)
            {
                kept.insert(place.slot);
            }
        }
    }
    let only: BTreeSet<StackSlot> = taken.difference(&kept).copied().collect();
    if only.is_empty() {
        return only;
    }

    match cold {
        Cold::Copied => only,
        Cold::Left => only.intersection(&touched_outside(func, survey, &calls)).copied().collect(),
    }
}

/// The slots a plain access or a bulk copy touches in a block that holds none of `calls`.
fn touched_outside(func: &Function, survey: &Survey, calls: &BTreeSet<Inst>) -> BTreeSet<StackSlot> {
    let panicking: BTreeSet<Block> = calls.iter().filter_map(|&call| func.layout.inst_block(call)).collect();
    let outside = |inst: Inst| func.layout.inst_block(inst).is_some_and(|block| !panicking.contains(&block));

    let mut touched: BTreeSet<StackSlot> = BTreeSet::new();
    for (&inst, access) in &survey.accesses {
        if outside(inst) {
            touched.insert(access.place.slot);
        }
    }
    for (&inst, copy) in &survey.bulk {
        if !outside(inst) {
            continue;
        }
        for end in [copy.to, copy.from] {
            if let End::Slot(place) = end {
                touched.insert(place.slot);
            }
        }
    }
    touched
}

/// Writes, before `call`, a fresh slot like `slot` and the copy of every byte of `slot` into it. Returns the
/// fresh slot.
fn copy_before(func: &mut Function, call: Inst, slot: StackSlot, pointer: Type) -> StackSlot {
    let data = func.sized_stack_slots[slot].clone();
    let bytes = data.size;
    let fresh = func.create_sized_stack_slot(data);

    let mut cursor = FuncCursor::new(func).at_inst(call);
    let from = cursor.ins().stack_addr(pointer, slot, 0);
    let to = cursor.ins().stack_addr(pointer, fresh, 0);
    let mut offset = 0;
    for ty in [types::I64, types::I32, types::I16, types::I8] {
        while bytes - offset >= ty.bytes() {
            let distance = i32::try_from(offset).expect("a copied slot is at most MOST_BYTES long");
            let value = cursor.ins().load(ty, MemFlagsData::new(), from, distance);
            cursor.ins().store(MemFlagsData::new(), value, to, distance);
            offset += ty.bytes();
        }
    }
    fresh
}
