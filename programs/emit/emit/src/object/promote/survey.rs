//! What a function does with its frame slots: which values are slot addresses, every access through one, every bulk
//! copy to or from one, and the slots whose address gets out.

use super::Parts;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{
    Endianness, ExternalName, Function, Inst, InstructionData, LibCall, Opcode, StackSlot, Type, Value, ValueDef, types,
};
use std::collections::{BTreeMap, BTreeSet};

/// The most bytes of a `memcpy` the pass turns into values.
const BULK_BYTES: i64 = 64;

/// How many constant operations a constant offset or count is followed through.
pub(super) const CONSTANT_DEPTH: usize = 4;

/// A byte of a slot: what a slot address points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Place {
    pub(super) slot: StackSlot,
    pub(super) offset: i64,
}

/// One plain load or store through a slot address.
#[derive(Debug, Clone, Copy)]
pub(super) struct Access {
    pub(super) place: Place,
    pub(super) ty: Type,
    pub(super) store: bool,
    /// Whether the access only moves bytes: a load whose every use is the value of a store, or a store of such a
    /// load. Its width says nothing about the fields under it.
    pub(super) moves: bool,
}

/// One end of a bulk copy.
#[derive(Debug, Clone, Copy)]
pub(super) enum End {
    Slot(Place),
    /// Memory that is not a slot of this function: the call's own argument is its address.
    Memory,
}

/// A `memcpy` or `memmove` of a constant count of bytes with a slot at one end or both, whose result is unused.
#[derive(Debug, Clone, Copy)]
pub(super) struct Bulk {
    pub(super) to: End,
    pub(super) from: End,
    pub(super) bytes: i64,
}

/// How a slot's address gets out of the accesses the pass understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Escape {
    /// Only as an argument of this one plain call.
    Call(Inst),
    /// Any other way, or through several calls.
    Other,
}

pub(super) struct Survey {
    /// The slot address each address value holds.
    pub(super) address: BTreeMap<Value, Place>,
    /// The slots some `stack_addr` names.
    pub(super) named: BTreeSet<StackSlot>,
    /// Each `iadd` that only computes a slot address.
    pub(super) derived: BTreeMap<Inst, StackSlot>,
    /// Each block parameter that holds one same slot address on every edge.
    pub(super) carried: Vec<(Value, StackSlot)>,
    pub(super) accesses: BTreeMap<Inst, Access>,
    /// The accesses in layout order.
    pub(super) order: Vec<Inst>,
    pub(super) bulk: BTreeMap<Inst, Bulk>,
    /// The slots that stay in memory because their address gets out, and how.
    pub(super) escapes: BTreeMap<StackSlot, Escape>,
    /// Each time a slot was found to stay: the slot and the instruction that keeps it, in layout order but for
    /// the copies whose result is used, which come last. `left.rs` and `diverging.rs` read it.
    pub(super) because: Vec<(StackSlot, Inst)>,
    /// Whether each value is a key of `address`: the test nearly every operand fails, without a search of the map.
    known: SecondaryMap<Value, bool>,
    uses: SecondaryMap<Value, u32>,
    stores: SecondaryMap<Value, u32>,
    /// The parts of the pass the survey was made for: what it sees through and what it lets escape.
    parts: Parts,
}

impl Survey {
    /// How many operands of the function's instructions are this value.
    pub(super) fn uses(&self, value: Value) -> u32 {
        self.uses[value]
    }

    /// The slot address the value holds, when it holds one.
    fn place(&self, value: Value) -> Option<Place> {
        if !self.known[value] {
            return None;
        }
        self.address.get(&value).copied()
    }

    /// Records that the value holds a slot address.
    fn found(&mut self, value: Value, place: Place) {
        self.address.insert(value, place);
        self.known[value] = true;
    }

    /// How many constant operations a constant is followed through: none without the constant-index part.
    fn constant_depth(&self) -> usize {
        if self.parts.index {
            CONSTANT_DEPTH
        } else {
            0
        }
    }

    /// Whether the value is used, and only as the value plain stores write.
    fn only_stored(&self, value: Value) -> bool {
        self.uses[value] > 0 && self.uses[value] == self.stores[value]
    }

    fn escape(&mut self, slot: StackSlot, how: Escape, by: Inst) {
        self.because.push((slot, by));
        let known = self.escapes.get(&slot).copied();
        let merged = match (known, how) {
            (None, how) => how,
            (Some(Escape::Call(one)), Escape::Call(other)) if one == other => how,
            _ => Escape::Other,
        };
        self.escapes.insert(slot, merged);
    }
}

/// Surveys the function for a pass with `parts` on.
pub(super) fn survey(func: &Function, parts: Parts) -> Survey {
    let mut survey = Survey {
        address: BTreeMap::new(),
        named: BTreeSet::new(),
        derived: BTreeMap::new(),
        carried: Vec::new(),
        accesses: BTreeMap::new(),
        order: Vec::new(),
        bulk: BTreeMap::new(),
        escapes: BTreeMap::new(),
        because: Vec::new(),
        known: SecondaryMap::new(),
        uses: SecondaryMap::with_capacity(func.dfg.num_values()),
        stores: SecondaryMap::with_capacity(func.dfg.num_values()),
        parts,
    };
    addresses(func, &mut survey);
    if survey.address.is_empty() {
        return survey;
    }

    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            let computes_address = match func.dfg.insts[inst] {
                InstructionData::StackAddr { .. } => true,
                InstructionData::Binary { opcode: Opcode::Iadd, .. } => survey.derived.contains_key(&inst),
                _ => false,
            };
            if computes_address {
                continue;
            }
            for value in func.dfg.inst_values(inst) {
                survey.uses[func.dfg.resolve_aliases(value)] += 1;
            }
            if let Some((address, offset, ty, store)) = plain_access(func, inst) {
                through(func, &mut survey, inst, address, offset, ty, store);
                continue;
            }
            if bulk(func, &mut survey, inst) {
                continue;
            }
            if has_edges(func, inst) {
                passed(func, &mut survey, inst);
                continue;
            }
            let how = match func.dfg.insts[inst].opcode() {
                Opcode::Call => Escape::Call(inst),
                _ => Escape::Other,
            };
            for operand in func.dfg.inst_values(inst) {
                if let Some(place) = survey.place(func.dfg.resolve_aliases(operand)) {
                    survey.escape(place.slot, how, inst);
                }
            }
        }
    }

    // A copy whose result something uses stays a call, and a call sees the slot.
    let copies: Vec<(Inst, Bulk)> = survey.bulk.iter().map(|(&inst, &bulk)| (inst, bulk)).collect();
    for (inst, copy) in copies {
        let result_used = func.dfg.inst_results(inst).iter().any(|&result| survey.uses[result] > 0);
        if result_used {
            for end in [copy.to, copy.from] {
                if let End::Slot(place) = end {
                    survey.escape(place.slot, Escape::Other, inst);
                }
            }
        }
    }

    // Which accesses only move bytes: none without the chunk-copy part, so each is a field.
    if !parts.chunks {
        return survey;
    }
    let order = survey.order.clone();
    for inst in order {
        let access = survey.accesses[&inst];
        let moves = if access.store {
            let InstructionData::Store { args: [value, _], .. } = func.dfg.insts[inst] else {
                unreachable!("a store access is a store")
            };
            let value = func.dfg.resolve_aliases(value);
            let loaded = loaded_by(func, value);
            let from_a_slot = loaded.is_some_and(|load| survey.accesses.contains_key(&load));
            let used_once = survey.uses[value] == 1;
            let source_fits = from_a_slot || used_once;
            loaded.is_some() && survey.only_stored(value) && source_fits
        } else {
            survey.only_stored(func.dfg.first_result(inst))
        };
        survey.accesses.insert(inst, Access { moves, ..access });
    }
    survey
}

/// For each plain call that is the only way some slot's address gets out: the loads, stores and bulk copies of
/// those slots, which would become values if the call were inlined. One walk of the function; `inline.rs` weighs a
/// call by it.
#[allow(dead_code, reason = "for inline.rs, which weighs a call by it once the inlining seat's allowance lands")]
pub(in super::super) fn pinned_by_calls(func: &Function) -> BTreeMap<Inst, usize> {
    let survey = survey(func, Parts::ALL);
    let mut count: BTreeMap<StackSlot, usize> = BTreeMap::new();
    for access in survey.accesses.values() {
        *count.entry(access.place.slot).or_default() += 1;
    }
    for copy in survey.bulk.values() {
        for end in [copy.to, copy.from] {
            if let End::Slot(place) = end {
                *count.entry(place.slot).or_default() += 1;
            }
        }
    }
    let mut pinned = BTreeMap::new();
    for (slot, how) in &survey.escapes {
        let freed = count.get(slot).copied().unwrap_or_default();
        if let Escape::Call(call) = how
            && freed > 0
        {
            *pinned.entry(*call).or_default() += freed;
        }
    }
    pinned
}

/// Finds every value that is a slot address: a `stack_addr`, an `iadd` of an address and a constant, and a block
/// parameter that is passed one same address on every edge.
fn addresses(func: &Function, survey: &mut Survey) {
    let mut sums: Vec<Inst> = Vec::new();
    let mut branches: Vec<Inst> = Vec::new();
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            match func.dfg.insts[inst] {
                InstructionData::StackAddr { stack_slot, offset, .. } => {
                    let place = Place { slot: stack_slot, offset: i64::from(offset) };
                    survey.found(func.dfg.first_result(inst), place);
                    survey.named.insert(stack_slot);
                }
                InstructionData::Binary { opcode: Opcode::Iadd, .. } => {
                    let found = derive(func, survey, inst);
                    if !found {
                        sums.push(inst);
                    }
                }
                _ if has_edges(func, inst) => branches.push(inst),
                _ => {}
            }
        }
    }
    if survey.address.is_empty() {
        return;
    }

    // Sums and parameters whose operands were not known as addresses yet, until nothing more is found.
    let mut changed = true;
    while changed {
        changed = false;
        for (parameter, place) in carried(func, survey, &branches) {
            survey.found(parameter, place);
            survey.carried.push((parameter, place.slot));
            changed = true;
        }
        let before = sums.len();
        sums.retain(|&inst| !derive(func, survey, inst));
        changed |= sums.len() != before;
    }
}

/// Records an `iadd` as a slot address when it adds a constant that is not negative to one and stays inside the slot
/// (one past its end included). Returns whether it did.
fn derive(func: &Function, survey: &mut Survey, inst: Inst) -> bool {
    let InstructionData::Binary { opcode: Opcode::Iadd, args } = func.dfg.insts[inst] else {
        return false;
    };
    let one = func.dfg.resolve_aliases(args[0]);
    let other = func.dfg.resolve_aliases(args[1]);
    let known = [(one, other), (other, one)].into_iter().find_map(|(address, delta)| {
        let place = survey.place(address)?;
        let delta = constant(func, delta, survey.constant_depth())?;
        Some((place, delta))
    });
    let Some((base, delta)) = known else {
        return false;
    };
    let size = i64::from(func.sized_stack_slots[base.slot].size);
    let offset = base.offset.checked_add(delta).filter(|&offset| delta >= 0 && offset <= size);
    let Some(offset) = offset else {
        return false;
    };
    survey.found(func.dfg.first_result(inst), Place { slot: base.slot, offset });
    survey.derived.insert(inst, base.slot);
    true
}

/// The block parameters not yet known as addresses that every edge passes one same slot address.
fn carried(func: &Function, survey: &Survey, branches: &[Inst]) -> Vec<(Value, Place)> {
    if !survey.parts.carried {
        return Vec::new();
    }

    // What each parameter that is passed some address is passed on every edge: the address, or nothing once two
    // edges differ or one passes something else. With no address passed to a block, which is most functions, the
    // first walk finds nothing and is the whole cost.
    let mut passed: BTreeMap<Value, Place> = BTreeMap::new();
    for_each_argument(func, branches, |parameter, argument| {
        let Some(place) = argument.and_then(|value| survey.place(value)) else {
            return;
        };
        if !survey.known[parameter] {
            passed.insert(parameter, place);
        }
    });
    if passed.is_empty() {
        return Vec::new();
    }
    let mut differs: BTreeSet<Value> = BTreeSet::new();
    for_each_argument(func, branches, |parameter, argument| {
        let Some(&wanted) = passed.get(&parameter) else {
            return;
        };
        let place = argument.and_then(|value| survey.place(value));
        let same = place == Some(wanted);
        if !same {
            differs.insert(parameter);
        }
    });
    passed.into_iter().filter(|(parameter, _)| !differs.contains(parameter)).collect()
}

/// Calls `visit` with each block parameter and the value an edge passes it, for every edge of the branches; the
/// value is nothing when the edge passes a result of its own `try_call`.
fn for_each_argument(func: &Function, branches: &[Inst], mut visit: impl FnMut(Value, Option<Value>)) {
    for &inst in branches {
        let destinations = func.dfg.insts[inst].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
        for call in destinations {
            let parameters = func.dfg.block_params(call.block(&func.dfg.value_lists));
            for (argument, &parameter) in call.args(&func.dfg.value_lists).zip(parameters) {
                visit(parameter, argument.as_value().map(|value| func.dfg.resolve_aliases(value)));
            }
        }
    }
}

/// Records a plain load or store: an access when its address is a slot's, and an escape of the slot whose address
/// it stores as a value.
fn through(func: &Function, survey: &mut Survey, inst: Inst, address: Value, offset: i64, ty: Type, store: bool) {
    if store {
        let InstructionData::Store { args: [value, _], .. } = func.dfg.insts[inst] else {
            unreachable!("a plain store is a store")
        };
        let value = func.dfg.resolve_aliases(value);
        survey.stores[value] += 1;
        if let Some(place) = survey.place(value) {
            survey.escape(place.slot, Escape::Other, inst);
        }
    }
    let Some(base) = survey.place(func.dfg.resolve_aliases(address)) else {
        return;
    };
    let place = Place { slot: base.slot, offset: base.offset + offset };
    let size = i64::from(func.sized_stack_slots[place.slot].size);
    let inside = place.offset >= 0 && place.offset + i64::from(ty.bytes()) <= size;
    let little_endian = func.dfg.insts[inst]
        .memflags_data(&func.dfg)
        .is_none_or(|flags| flags.explicit_endianness() != Some(Endianness::Big));
    let fits = inside && little_endian && promotable(ty);
    if !fits {
        survey.escape(place.slot, Escape::Other, inst);
    }
    survey.accesses.insert(inst, Access { place, ty, store, moves: false });
    survey.order.push(inst);
}

/// Records a `memcpy` or `memmove` of a constant count of bytes that has a slot at one end or both. Returns whether
/// the instruction is one; a count that is not constant or too large, or a range outside its slot, lets the slot
/// escape.
fn bulk(func: &Function, survey: &mut Survey, inst: Inst) -> bool {
    let InstructionData::Call { opcode: Opcode::Call, func_ref, .. } = func.dfg.insts[inst] else {
        return false;
    };
    let copies = matches!(
        func.dfg.ext_funcs[func_ref].name,
        ExternalName::LibCall(LibCall::Memcpy) | ExternalName::LibCall(LibCall::Memmove)
    );
    if !copies {
        return false;
    }
    let &[to, from, count] = func.dfg.inst_args(inst) else {
        return false;
    };
    let end = |value: Value| match survey.place(func.dfg.resolve_aliases(value)) {
        Some(place) => End::Slot(place),
        None => End::Memory,
    };
    let ends = [end(to), end(from)];
    let at_a_slot = ends.iter().any(|end| matches!(end, End::Slot(_)));
    let count_is_address = survey.known[func.dfg.resolve_aliases(count)];
    let ours = survey.parts.bulk && at_a_slot && !count_is_address;
    if !ours {
        return false;
    }
    let bytes = constant(func, count, survey.constant_depth()).filter(|bytes| (0..=BULK_BYTES).contains(bytes));
    for end in ends {
        let End::Slot(place) = end else {
            continue;
        };
        let size = i64::from(func.sized_stack_slots[place.slot].size);
        let inside = bytes.is_some_and(|bytes| place.offset + bytes <= size);
        if !inside {
            survey.escape(place.slot, Escape::Other, inst);
        }
    }
    if let Some(bytes) = bytes {
        survey.bulk.insert(inst, Bulk { to: ends[0], from: ends[1], bytes });
    }
    true
}

/// Records the escape of each slot whose address a branch passes to a parameter that does not carry that address.
fn passed(func: &Function, survey: &mut Survey, inst: Inst) {
    let mut escaped = Vec::new();
    for_each_argument(func, &[inst], |parameter, argument| {
        let Some(place) = argument.and_then(|value| survey.place(value)) else {
            return;
        };
        let carried = survey.place(parameter);
        if carried != Some(place) {
            escaped.push(place.slot);
        }
    });
    // A branch also has operands that are not block arguments: a condition, an index, the arguments of a `try_call`.
    for &argument in func.dfg.inst_args(inst) {
        if let Some(place) = survey.place(func.dfg.resolve_aliases(argument)) {
            escaped.push(place.slot);
        }
    }
    for slot in escaped {
        survey.escape(slot, Escape::Other, inst);
    }
}

/// The plain `load` that makes the value, when one does.
pub(super) fn loaded_by(func: &Function, value: Value) -> Option<Inst> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    let plain = matches!(func.dfg.insts[inst], InstructionData::Load { opcode: Opcode::Load, .. });
    plain.then_some(inst)
}

/// The constant an integer value is: an `iconst`, or an `iadd`, `imul` or `ishl` of constants, which is how a
/// constant array index reaches an address.
pub(super) fn constant(func: &Function, value: Value, depth: usize) -> Option<i64> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
        InstructionData::Binary { opcode, args } if depth > 0 => {
            let one = constant(func, args[0], depth - 1)?;
            let other = constant(func, args[1], depth - 1)?;
            match opcode {
                Opcode::Iadd => one.checked_add(other),
                Opcode::Imul => one.checked_mul(other),
                Opcode::Ishl => u32::try_from(other).ok().and_then(|by| one.checked_shl(by)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The address, offset, type and direction of a plain `load` or `store`.
pub(super) fn plain_access(func: &Function, inst: Inst) -> Option<(Value, i64, Type, bool)> {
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
pub(super) fn promotable(ty: Type) -> bool {
    let integer = ty.is_int() && ty.bits() <= 64;
    let float = ty == types::F32 || ty == types::F64;
    let vector = ty.is_vector() && ty.bits() == 128;
    integer || float || vector
}

/// Whether the instruction has edges to blocks: a branch, or a `try_call` with its normal and exception edges.
fn has_edges(func: &Function, inst: Inst) -> bool {
    !func.dfg.insts[inst].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables).is_empty()
}
