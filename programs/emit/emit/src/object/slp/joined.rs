//! Two adjacent loads joined into one value by an extension, a shift and a `bor`, loaded as that value.
//!
//! `rustc_codegen_cranelift` reads a pair of `u32` fields that is passed on as one `u64` as two loads,
//! `bor (uextend low), (ishl (uextend high), 32)`: nine WebAssembly operators where one load does it. The rewrite
//! takes that shape alone: both loads plain and of one width, the higher right above the lower, each used only by
//! its extension, the shift only by the `bor`, and the shift exactly the lower load's width. The value is then
//! the load of twice the width, extended by zeros when the `bor` is wider still.

use super::runs::Address;
use super::{Read, Uses, Walk, constant};
use cranelift_codegen::ir::{Inst, InstructionData, MemFlagsData, Opcode, TrapCode, Type, Value, ValueDef};

/// One `bor` that becomes a load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::object) struct Join {
    /// The `bor`, whose result becomes the wide load's.
    pub(super) bor: Inst,
    /// The two loads the wide one replaces. It is written before the later of them.
    pub(super) loads: [Inst; 2],
    pub(super) before: Inst,
    /// The two extensions and the shift, which nothing uses once the `bor` is gone and which name the loads.
    pub(super) unused: [Inst; 3],
    /// The type loaded: twice the width of each load.
    pub(super) loaded: Type,
    pub(super) from: Address,
    /// Whether and how the wide load may trap.
    pub(super) trap: Option<TrapCode>,
}

impl Join {
    pub(super) fn flags(&self) -> MemFlagsData {
        MemFlagsData::new().with_trap_code(self.trap)
    }
}

/// The join the `bor` makes of two of the block's loads, when it is one and nothing between the loads may change
/// what they read.
pub(super) fn at(walk: &Walk<'_>, bor: Inst, uses: &mut Uses) -> Option<Join> {
    let func = walk.func;
    let InstructionData::Binary { opcode: Opcode::Bor, args } = func.dfg.insts[bor] else {
        return None;
    };
    let sides = args.map(|side| func.dfg.resolve_aliases(side));
    let (low, shifted, (high, shift)) = match sides.map(|side| shifted_left(walk, side)) {
        [None, Some(found)] => (sides[0], sides[1], found),
        [Some(found), None] => (sides[1], sides[0], found),
        _ => return None,
    };
    let shift_used_once = uses.of(func, shifted) == 1;
    let unused = [low, high, shifted].map(|value| func.dfg.value_def(value).inst());
    let [Some(low_extension), Some(high_extension), Some(shift_inst)] = unused else {
        return None;
    };
    let low = extended(walk, low, uses)?;
    let high = extended(walk, high, uses)?;

    let narrow = func.dfg.value_type(func.dfg.first_result(low.inst));
    let same_width = narrow == func.dfg.value_type(func.dfg.first_result(high.inst));
    let loaded = narrow.double_width()?;
    let joined = func.dfg.value_type(func.dfg.first_result(bor));
    let fits = loaded.bits() <= joined.bits() && loaded.bits() <= 64;
    let adjacent = low.location.same_base(&high.location)
        && low
            .location
            .start()
            .zip(high.location.start())
            .is_some_and(|(low_start, high_start)| low_start + low.location.bytes() == high_start);
    let shifted_past_low = shift == i64::from(narrow.bits());
    if !(shift_used_once && same_width && fits && adjacent && shifted_past_low) {
        return None;
    }

    let (first, last) = match low.order < high.order {
        true => (low, high),
        false => (high, low),
    };
    if !walk.unchanged_between(first.order, last.order, &[&low.location, &high.location]) {
        return None;
    }
    let trap_of = |load: Inst| match func.dfg.insts[load] {
        InstructionData::Load { flags, .. } => func.dfg.mem_flags[flags].trap_code(),
        _ => None,
    };
    let trap = trap_of(low.inst);
    if trap != trap_of(high.inst) {
        return None;
    }
    let InstructionData::Load { arg, offset, .. } = func.dfg.insts[low.inst] else {
        return None;
    };
    let from = Address { base: arg, offset: i32::from(offset) };
    let unused = [low_extension, high_extension, shift_inst];
    Some(Join { bor, loads: [first.inst, last.inst], before: last.inst, unused, loaded, from, trap })
}

/// The value shifted and the constant number of bits, when `value` is a left shift by a constant.
fn shifted_left(walk: &Walk<'_>, value: Value) -> Option<(Value, i64)> {
    let func = walk.func;
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return None;
    };
    let InstructionData::Binary { opcode: Opcode::Ishl, args } = func.dfg.insts[inst] else {
        return None;
    };
    Some((func.dfg.resolve_aliases(args[0]), constant(func, args[1])?))
}

/// The block's load that `value` extends by zeros, when the extension is the load's only use and `value` is
/// used once.
fn extended<'walk>(walk: &'walk Walk<'_>, value: Value, uses: &mut Uses) -> Option<&'walk Read> {
    let func = walk.func;
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return None;
    };
    let InstructionData::Unary { opcode: Opcode::Uextend, arg } = func.dfg.insts[inst] else {
        return None;
    };
    let narrow = func.dfg.resolve_aliases(arg);
    let only_here = uses.of(func, value) == 1 && uses.of(func, narrow) == 1;
    walk.read(narrow).filter(|_| only_here)
}
