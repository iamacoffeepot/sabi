//! What the pass leaves in memory, and why: a report for whoever chooses the next rule.
//!
//! [`left_in_memory`] says of every slot a function still declares whether the pass would take it, and if not, each thing
//! that keeps it. It asks the pass's own survey and cutting, so it cannot disagree with them: a reason is the
//! instruction at which the survey let the slot escape, read again for what it is, or the refusal the cutting
//! gave. Nothing that is emitted depends on it.

use super::pieces::{self, Uncut};
use super::survey::{self, CONSTANT_DEPTH, End, Survey};
use super::{Parts, shares_a_jump_table, uses_of};
use cranelift_codegen::ir::{
    ArgumentPurpose, Endianness, ExternalName, Function, Inst, InstructionData, LibCall, Opcode, StackSlot, Type, Value,
};
use std::collections::{BTreeMap, BTreeSet};

/// One slot the function declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct Left {
    pub(in super::super) slot: StackSlot,
    pub(in super::super) bytes: u32,
    /// The plain loads and stores through the slot's addresses, and the ends of bulk copies at it.
    pub(in super::super) accesses: usize,
    pub(in super::super) kept: Kept,
}

/// Whether a slot stays in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) enum Kept {
    /// The pass takes the slot, as this many values.
    No { pieces: usize },
    /// The slot stays, for each of these reasons, in the order the survey met them: taking one away frees the
    /// slot only when it is the only one.
    By(Vec<Reason>),
}

/// One thing that keeps a slot in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Reason {
    /// Its address is an argument of a call. `unwinding` says the call has an exception edge (`try_call`).
    Call { callee: Callee, unwinding: bool },
    /// Its address is the value a store writes, into another slot of the frame or into memory outside it.
    Stored { into_frame: bool },
    /// Its address is passed to a block parameter that some edge passes another value.
    Passed,
    /// Its address is an operand of an instruction that is no access, copy, call or branch: an index that is no
    /// constant is an `iadd`.
    Operand(Opcode),
    /// An access through its address lies outside it.
    AccessOutside,
    /// An access through its address names big-endian order.
    AccessBigEndian,
    /// An access through its address is of a type the pass holds no value of.
    AccessType(Type),
    /// A bulk copy at it has a count that is no constant.
    CopyCount,
    /// A bulk copy at it moves this many bytes, more than the pass takes.
    CopyBytes(i64),
    /// A bulk copy at it runs past its end.
    CopyOutside,
    /// A bulk copy at it has a result something uses.
    CopyResult,
    /// Its accesses overlap in a way the pass does not cut.
    Uncut(Uncut),
    /// Two branches of the function share a jump table, so the pass leaves the function.
    JumpTable,
}

/// What a call calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Callee {
    /// A function by its name in the body: `namespace` and `index` of the user name.
    User {
        namespace: u32,
        index: u32,
    },
    Library(LibCall),
    /// A function the body names another way.
    Other,
    Indirect,
}

/// What the pass, with `parts` on, would do with each slot the function declares, in slot order.
pub(in super::super) fn left_in_memory(func: &Function, parts: Parts) -> Vec<Left> {
    let survey = survey::survey(func, parts);
    let mut accesses: BTreeMap<StackSlot, usize> = BTreeMap::new();
    for access in survey.accesses.values() {
        *accesses.entry(access.place.slot).or_default() += 1;
    }
    for copy in survey.bulk.values() {
        for end in [copy.to, copy.from] {
            if let End::Slot(place) = end {
                *accesses.entry(place.slot).or_default() += 1;
            }
        }
    }

    let mut reasons: BTreeMap<StackSlot, Vec<Reason>> = BTreeMap::new();
    for &(slot, inst) in &survey.because {
        let found = reason(func, &survey, parts, slot, inst);
        let known = reasons.entry(slot).or_default();
        if !known.contains(&found) {
            known.push(found);
        }
    }
    let uses = uses_of(func, &survey, parts);
    let whole_function = shares_a_jump_table(func);

    let mut all = Vec::with_capacity(func.sized_stack_slots.len());
    for (slot, data) in func.sized_stack_slots.iter() {
        let kept = match (whole_function, reasons.remove(&slot), uses.get(&slot)) {
            (true, _, _) => Kept::By(vec![Reason::JumpTable]),
            (false, Some(found), _) => Kept::By(found),
            (false, None, Some(uses)) => match pieces::cut(uses, parts) {
                Ok(cut) => Kept::No { pieces: cut.len() },
                Err(uncut) => Kept::By(vec![Reason::Uncut(uncut)]),
            },
            (false, None, None) => unreachable!("a slot the survey let escape has an instruction that did it"),
        };
        let accesses = accesses.get(&slot).copied().unwrap_or_default();
        all.push(Left { slot, bytes: data.size, accesses, kept });
    }
    all
}

/// What `inst`, at which the survey let `slot` escape, does with the slot.
fn reason(func: &Function, survey: &Survey, parts: Parts, slot: StackSlot, inst: Inst) -> Reason {
    let place_of = |value: Value| survey.address.get(&func.dfg.resolve_aliases(value)).copied();
    let is_slot = |value: Value| place_of(value).is_some_and(|place| place.slot == slot);

    if let Some((address, offset, ty, _)) = survey::plain_access(func, inst) {
        if let InstructionData::Store { args: [value, _], .. } = func.dfg.insts[inst]
            && is_slot(value)
        {
            return Reason::Stored { into_frame: place_of(address).is_some() };
        }
        let base = place_of(address).expect("an access that lets a slot escape goes through its address");
        let size = i64::from(func.sized_stack_slots[slot].size);
        let start = base.offset + offset;
        let inside = start >= 0 && start + i64::from(ty.bytes()) <= size;
        let big_endian = func.dfg.insts[inst]
            .memflags_data(&func.dfg)
            .is_some_and(|flags| flags.explicit_endianness() == Some(Endianness::Big));
        return match (inside, big_endian) {
            (false, _) => Reason::AccessOutside,
            (true, true) => Reason::AccessBigEndian,
            (true, false) => Reason::AccessType(ty),
        };
    }

    let opcode = func.dfg.insts[inst].opcode();
    if let Some(copy) = survey.bulk.get(&inst) {
        let size = i64::from(func.sized_stack_slots[slot].size);
        let runs_past = |end: End| match end {
            End::Slot(place) => place.slot == slot && place.offset + copy.bytes > size,
            End::Memory => false,
        };
        let outside = runs_past(copy.to) || runs_past(copy.from);
        return if outside {
            Reason::CopyOutside
        } else {
            Reason::CopyResult
        };
    }
    if let Some(count) = copy_count(func, survey, parts, inst) {
        let depth = if parts.index {
            CONSTANT_DEPTH
        } else {
            0
        };
        return match survey::constant(func, count, depth) {
            Some(bytes) => Reason::CopyBytes(bytes),
            None => Reason::CopyCount,
        };
    }

    let unwinding = matches!(opcode, Opcode::TryCall | Opcode::TryCallIndirect);
    let argument = func.dfg.inst_args(inst).iter().any(|&argument| is_slot(argument));
    let calls_with_it = opcode.is_call() && argument;
    if calls_with_it {
        return Reason::Call { callee: callee(func, inst), unwinding };
    }
    let has_edges =
        !func.dfg.insts[inst].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables).is_empty();
    if has_edges {
        return Reason::Passed;
    }
    Reason::Operand(opcode)
}

/// The count operand of a `memcpy` or `memmove` the survey read as a bulk copy and did not record: one whose
/// count is no constant or is more than the pass takes.
fn copy_count(func: &Function, survey: &Survey, parts: Parts, inst: Inst) -> Option<Value> {
    let InstructionData::Call { opcode: Opcode::Call, func_ref, .. } = func.dfg.insts[inst] else {
        return None;
    };
    let copies = matches!(
        func.dfg.ext_funcs[func_ref].name,
        ExternalName::LibCall(LibCall::Memcpy) | ExternalName::LibCall(LibCall::Memmove)
    );
    let &[_, _, count] = func.dfg.inst_args(inst) else {
        return None;
    };
    let count_is_address = survey.address.contains_key(&func.dfg.resolve_aliases(count));
    let read_as_copy = parts.bulk && copies && !count_is_address;
    read_as_copy.then_some(count)
}

fn callee(func: &Function, inst: Inst) -> Callee {
    let func_ref = match func.dfg.insts[inst] {
        InstructionData::Call { func_ref, .. } | InstructionData::TryCall { func_ref, .. } => func_ref,
        _ => return Callee::Indirect,
    };
    match func.dfg.ext_funcs[func_ref].name {
        ExternalName::User(reference) => {
            let name = &func.params.user_named_funcs()[reference];
            Callee::User { namespace: name.namespace, index: name.index }
        }
        ExternalName::LibCall(library) => Callee::Library(library),
        _ => Callee::Other,
    }
}

/// What a slot that only direct calls keep would gain if its values were held between the calls, counted the
/// cheap way: inside one block, with no join. A guide to how much a rule across calls could take, not the rule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in super::super) struct Between {
    /// The calls that take the slot's address only where the callee's signature has its return slot.
    pub(in super::super) returns: usize,
    /// The calls that take it as any other argument.
    pub(in super::super) arguments: usize,
    /// Of both, the calls a trap follows at once: they never return.
    pub(in super::super) never_return: usize,
    /// Of both, the calls with an exception edge.
    pub(in super::super) unwinding: usize,
    pub(in super::super) loads: usize,
    pub(in super::super) stores: usize,
    /// Loads of bytes an earlier load or store of the same block gave, at the same offset and type, with no
    /// call that takes the address between.
    pub(in super::super) repeated: usize,
    /// The same when only a call that takes the address as its return slot is taken to write the slot.
    pub(in super::super) repeated_if_read: usize,
    /// Stores a later store of the same block replaces before any load of the slot or call that takes it.
    pub(in super::super) dead_stores: usize,
}

/// The count of [`Between`] for every slot of `func` that stays in memory for direct calls and nothing else.
pub(in super::super) fn between_calls(func: &Function, parts: Parts) -> BTreeMap<StackSlot, Between> {
    let by_calls_only = |left: &Left| match &left.kept {
        Kept::By(reasons) => {
            reasons.iter().all(|reason| matches!(reason, Reason::Call { callee: Callee::User { .. }, .. }))
        }
        Kept::No { .. } => false,
    };
    let kept = left_in_memory(func, parts).into_iter().filter(by_calls_only);
    let mut found: BTreeMap<StackSlot, Between> = kept.map(|left| (left.slot, Between::default())).collect();
    let survey = survey::survey(func, parts);

    for block in func.layout.blocks() {
        let mut known: BTreeSet<Read> = BTreeSet::new();
        let mut known_if_read: BTreeSet<Read> = BTreeSet::new();
        let mut unread: BTreeSet<Read> = BTreeSet::new();
        for inst in func.layout.block_insts(block) {
            if let Some(access) = survey.accesses.get(&inst) {
                let slot = access.place.slot;
                let Some(row) = found.get_mut(&slot) else {
                    continue;
                };
                let key = (slot, access.place.offset, access.ty.bytes(), access.ty.is_int());
                if access.store {
                    row.stores += 1;
                    row.dead_stores += usize::from(unread.contains(&key));
                    known.retain(|&other| !overlap(other, key));
                    known_if_read.retain(|&other| !overlap(other, key));
                    unread.insert(key);
                } else {
                    row.loads += 1;
                    row.repeated += usize::from(known.contains(&key));
                    row.repeated_if_read += usize::from(known_if_read.contains(&key));
                    unread.retain(|&(other, ..)| other != slot);
                }
                known.insert(key);
                known_if_read.insert(key);
                continue;
            }
            if let Some(copy) = survey.bulk.get(&inst) {
                for end in [copy.to, copy.from] {
                    if let End::Slot(place) = end {
                        known.retain(|&(other, ..)| other != place.slot);
                        known_if_read.retain(|&(other, ..)| other != place.slot);
                        unread.retain(|&(other, ..)| other != place.slot);
                    }
                }
                continue;
            }
            if !func.dfg.insts[inst].opcode().is_call() {
                continue;
            }

            let return_at = return_position(func, inst);
            let mut taken: BTreeMap<StackSlot, bool> = BTreeMap::new();
            for (position, &argument) in func.dfg.inst_args(inst).iter().enumerate() {
                if let Some(place) = survey.address.get(&func.dfg.resolve_aliases(argument)) {
                    *taken.entry(place.slot).or_insert(true) &= return_at == Some(position);
                }
            }
            let trap_follows =
                func.layout.next_inst(inst).is_some_and(|next| func.dfg.insts[next].opcode() == Opcode::Trap);
            let unwinding = func.dfg.insts[inst].opcode() == Opcode::TryCall;
            for (slot, as_return) in taken {
                let Some(row) = found.get_mut(&slot) else {
                    continue;
                };
                row.returns += usize::from(as_return);
                row.arguments += usize::from(!as_return);
                row.never_return += usize::from(trap_follows);
                row.unwinding += usize::from(unwinding);
                known.retain(|&(other, ..)| other != slot);
                unread.retain(|&(other, ..)| other != slot);
                if as_return {
                    known_if_read.retain(|&(other, ..)| other != slot);
                }
            }
        }
    }
    found
}

/// Some bytes of a slot as one access reads or writes them: the slot, the offset, the width, and whether the
/// value is an integer.
type Read = (StackSlot, i64, u32, bool);

/// Whether two accesses of one slot share a byte.
fn overlap(one: Read, other: Read) -> bool {
    let same_slot = one.0 == other.0;
    let starts_before_end = one.1 < other.1 + i64::from(other.2);
    let ends_after_start = other.1 < one.1 + i64::from(one.2);
    same_slot && starts_before_end && ends_after_start
}

/// Where the signature a direct call names has its return slot, if it has one.
fn return_position(func: &Function, inst: Inst) -> Option<usize> {
    let func_ref = match func.dfg.insts[inst] {
        InstructionData::Call { func_ref, .. } | InstructionData::TryCall { func_ref, .. } => func_ref,
        _ => return None,
    };
    let signature = &func.dfg.signatures[func.dfg.ext_funcs[func_ref].signature];
    signature.params.iter().position(|parameter| parameter.purpose == ArgumentPurpose::StructReturn)
}
