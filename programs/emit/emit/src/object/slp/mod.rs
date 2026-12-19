//! Stores at adjacent addresses, each run of them written as fewer and wider ones, and adjacent loads that are
//! joined into one value, loaded as that value.
//!
//! A struct written field by field (`Vec::new()` is three words; an `Option<u32>` a tag and a number) reaches the
//! lowering as one store a field, and each costs the module an address, a value and a store. No step before this
//! one joins them, and the engine that runs the module does not either. A run of stores is rewritten here in three
//! cases, each a part with a switch of its own:
//!
//! - Every value is a constant ([`Source::Constant`]): the bytes the run writes are known, so they are cut again
//!   into the widest pieces that cover them, each stored as one constant. Three `i32` zeros become an `i64` and
//!   an `i32`.
//! - Every value is a load, and the loads read adjacent bytes in the same order ([`Source::Loaded`]): the run only
//!   moves bytes, so both sides are cut again the same way, one load and one store a piece. Every use of each load
//!   is a store of a run that is rewritten ([`find`]); a value stored to two places is loaded wide once.
//! - The values are the parts one value was cut into, in order and all of them ([`Source::Part`]): an `i64` whose
//!   low and high halves are stored side by side is stored whole.
//!
//! A run is rewritten only when it comes out as fewer stores. The fourth part is the same for loads alone
//! (`joined.rs`): two adjacent loads, each extended by zeros, the higher shifted up and the two joined by `bor`,
//! are one load of the joined width.
//!
//! The pieces are at most eight bytes: a vector piece would need a sixteen-byte constant in the module for a run
//! of constants, and the tree holds eight runs of copies that long.
//!
//! What makes it sound, in one block ([`Walk`]): the stores of a run all wait for the last of them, where the wide
//! stores are written, and the loads of a copy or of a joined value all wait for the last of the loads. So
//!
//! - a store waits only past instructions that cannot tell: ones with no effect, loads shown to read none of its
//!   bytes, and stores shown to write none of them ([`Location::apart_from`]). Anything else ends the wait of
//!   every store before it: a call, a trap, a load or a store that may touch the bytes, or one this pass cannot
//!   place. Two stores that wait at once are thus never of the same byte, and their order does not matter;
//! - a load waits only past instructions that cannot change what it reads: between the first and the last load of
//!   a copy stands no call, no trap, and no store but those shown to write none of the bytes the copy reads. The
//!   copy's own stores are among them, so a copy whose two sides may overlap is joined only when every load
//!   comes before every store, as `rustc_codegen_cranelift` writes a pair.
//!
//! A wide access reaches exactly the bytes of the ones it replaces, so it faults when one of them would have. What
//! differs is which of the run's bytes were written before the fault, and which of its loads had run: nothing can
//! read that, since a fault ends the program. The wide access may fault only as its parts might: it is `notrap`
//! when all of them were, and a run whose parts name different trap codes is left. It never claims `aligned`: the
//! parts say nothing of the alignment of a wider access, and neither target needs it.
//!
//! Byte order: both targets are little-endian, and an access that asks for big-endian is no part of a run.
//!
//! The lowering leaves out an instruction without effect whose value nothing uses, so the shifts and reductions a
//! run of parts leaves unused are left for it; a load, and what names a load, is removed here.

mod joined;
mod runs;
mod write;

use super::hoist::Location;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{Block, Endianness, Function, Inst, InstructionData, Opcode, Type, Value, ValueDef};
use joined::Join;
use runs::Run;
use std::collections::BTreeSet;

/// The most stores that wait at once, and the most loads and writers of a block that are remembered: what keeps
/// the pass linear in a block's length.
const MOST_TRACKED: usize = 64;

/// What one run of the pass wrote.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Merged {
    /// Runs of constant stores rewritten.
    pub(super) constant_runs: usize,
    /// Runs of copies rewritten.
    pub(super) copy_runs: usize,
    /// Runs of the parts of one value rewritten.
    pub(super) split_runs: usize,
    /// Stores fewer than before, over all runs.
    pub(super) stores: usize,
    /// Pairs of loads joined by shifts that became one load.
    pub(super) joined_loads: usize,
}

/// Which kinds of rewrite the pass makes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Parts {
    /// Runs of constants.
    pub(super) constants: bool,
    /// Runs of copies.
    pub(super) copies: bool,
    /// Runs of the parts one value was cut into.
    pub(super) split: bool,
    /// Loads joined into one value.
    pub(super) joined: bool,
}

impl Parts {
    const fn stores(self) -> bool {
        self.constants || self.copies || self.split
    }
}

/// What [`find`] found to rewrite.
#[derive(Default)]
pub(in crate::object) struct Found {
    runs: Vec<Run>,
    joins: Vec<Join>,
}

impl Found {
    pub(super) fn is_empty(&self) -> bool {
        self.runs.is_empty() && self.joins.is_empty()
    }
}

/// Every run of the function that would come out as fewer stores, and every pair of loads joined into one value.
/// It reads the function only: a function with neither costs no more than this look.
///
/// A run of copies is kept only when every use of each of its loads is a store of a run that is kept: the load
/// would otherwise stay for that use, and the run would read its bytes a second time. A load with such a use is
/// barred as a source and the function is walked again, so that the stores on either side of it still make their
/// own runs. Each further walk bars a load more, and most functions take one.
pub(super) fn find(func: &Function, parts: Parts) -> Found {
    if !may_hold_one(func, parts) {
        return Found::default();
    }
    let mut uses = Uses::default();
    let mut barred: BTreeSet<Value> = BTreeSet::new();
    loop {
        let mut found = Found::default();
        for block in func.layout.blocks() {
            let mut state = Walk::new(func, &barred);
            state.through(block, parts, &mut uses, &mut found);
        }
        let kept_for_others = runs::loads_used_elsewhere(func, &mut uses, &found.runs);
        if kept_for_others.is_empty() {
            return found;
        }
        barred.extend(kept_for_others);
    }
}

/// Writes what [`find`] gave for the function as it still is.
pub(super) fn write(func: &mut Function, found: &Found) -> Merged {
    let mut merged = Merged::default();
    let mut replaced = Vec::new();
    let mut wide_loads = write::WideLoads::default();
    for run in &found.runs {
        write::run(func, run, &mut wide_loads, &mut replaced);
        match run.kind {
            runs::Kind::Constants => merged.constant_runs += 1,
            runs::Kind::Copies => merged.copy_runs += 1,
            runs::Kind::Split => merged.split_runs += 1,
        }
        merged.stores += run.stores_saved();
    }
    for join in &found.joins {
        write::join(func, join, &mut replaced);
        merged.joined_loads += 1;
    }
    write::remove(func, &replaced);
    merged
}

/// Whether some block has two stores of a kind a run is made of with no call between them, or a `bor` of a shift:
/// what every run and every joined pair has, read from the instructions alone.
fn may_hold_one(func: &Function, parts: Parts) -> bool {
    for block in func.layout.blocks() {
        let mut one_waits = false;
        for inst in func.layout.block_insts(block) {
            match func.dfg.insts[inst] {
                InstructionData::Store { opcode: Opcode::Store, args, .. } if parts.stores() => {
                    let wanted = match source_opcode(func, args[0]) {
                        Some(Opcode::Iconst) => parts.constants,
                        Some(Opcode::Load) => parts.copies,
                        Some(Opcode::Ireduce) => parts.split,
                        _ => false,
                    };
                    if wanted && one_waits {
                        return true;
                    }
                    one_waits |= wanted;
                }
                InstructionData::Binary { opcode: Opcode::Bor, args } if parts.joined => {
                    if args.iter().any(|&side| source_opcode(func, side) == Some(Opcode::Ishl)) {
                        return true;
                    }
                }
                data if data.opcode().is_call() => one_waits = false,
                _ => {}
            }
        }
    }
    false
}

/// The opcode of the instruction whose first result `value` is.
fn source_opcode(func: &Function, value: Value) -> Option<Opcode> {
    match func.dfg.value_def(func.dfg.resolve_aliases(value)) {
        ValueDef::Result(inst, 0) => Some(func.dfg.insts[inst].opcode()),
        _ => None,
    }
}

/// How often each value is used, and how often as the value of a plain store, counted when a copy or a joined
/// pair first asks.
#[derive(Default)]
struct Uses {
    counted: Option<Counts>,
}

#[derive(Default)]
struct Counts {
    /// Instruction operands and branch arguments that are the value.
    all: SecondaryMap<Value, u32>,
    /// Plain stores that store the value.
    stored: SecondaryMap<Value, u32>,
}

impl Uses {
    fn counts(&mut self, func: &Function) -> &Counts {
        self.counted.get_or_insert_with(|| {
            let mut counts = Counts::default();
            for block in func.layout.blocks() {
                for inst in func.layout.block_insts(block) {
                    for used in func.dfg.inst_values(inst) {
                        counts.all[func.dfg.resolve_aliases(used)] += 1;
                    }
                    if let InstructionData::Store { opcode: Opcode::Store, args, .. } = func.dfg.insts[inst] {
                        counts.stored[func.dfg.resolve_aliases(args[0])] += 1;
                    }
                }
            }
            counts
        })
    }

    /// How many instruction operands and branch arguments are `value`.
    fn of(&mut self, func: &Function, value: Value) -> u32 {
        self.counts(func).all[value]
    }

    /// Whether every use of `value` is as the value of a plain store.
    fn only_stored(&mut self, func: &Function, value: Value) -> bool {
        let counts = self.counts(func);
        counts.all[value] == counts.stored[value]
    }
}

/// Where a store's value comes from, when it is one a run is made of.
#[derive(Clone)]
enum Source {
    /// A constant: its bits, cut to the store's size.
    Constant(u64),
    /// A load in the same block, with nothing between that a load may not wait past.
    Loaded(Read),
    /// The bytes of `whole` from `skipped` bytes above its lowest: `ireduce` of `whole`, or of `whole` shifted
    /// right by a constant number of whole bytes.
    Part { whole: Value, skipped: u32 },
}

/// A load a copy may be made of.
#[derive(Clone)]
struct Read {
    inst: Inst,
    location: Location,
    /// The load's place among the block's memory instructions.
    order: usize,
}

/// A store that waits for the last of its run.
#[derive(Clone)]
struct Waiting {
    inst: Inst,
    location: Location,
    source: Source,
}

/// What a block's loads may not wait past.
struct Writer {
    /// Its place among the block's memory instructions.
    order: usize,
    /// The bytes a store writes. `None`: a call, a trap, or a write this pass cannot place.
    location: Option<Location>,
}

/// One block's state on the way through it.
struct Walk<'a> {
    func: &'a Function,
    /// The loads that are no source of a copy: each has a use that would keep it.
    barred: &'a BTreeSet<Value>,
    /// The stores that wait, no two of which share a byte.
    waiting: Vec<Waiting>,
    /// The block's loads that a store's value may be.
    reads: Vec<(Value, Read)>,
    writers: Vec<Writer>,
    /// Loads and writers at or before this place were forgotten: no copy reaches back past it.
    forgotten: usize,
    order: usize,
}

impl<'a> Walk<'a> {
    fn new(func: &'a Function, barred: &'a BTreeSet<Value>) -> Self {
        Self { func, barred, waiting: Vec::new(), reads: Vec::new(), writers: Vec::new(), forgotten: 0, order: 0 }
    }

    /// Goes through one block: what it finds there is added to `found`.
    fn through(&mut self, block: Block, parts: Parts, uses: &mut Uses, found: &mut Found) {
        let func = self.func;
        for inst in func.layout.block_insts(block) {
            let data = func.dfg.insts[inst];
            let opcode = data.opcode();
            match data {
                InstructionData::Load { .. } => match Location::read_by(func, inst) {
                    Some(location) => self.load(inst, location, &mut found.runs),
                    None => self.barrier(&mut found.runs),
                },
                InstructionData::Store { .. } => match Location::written_by(func, inst) {
                    Some(location) => self.store(inst, location, parts, uses, &mut found.runs),
                    None => self.barrier(&mut found.runs),
                },
                InstructionData::Binary { opcode: Opcode::Bor, .. } if parts.joined => {
                    found.joins.extend(joined::at(self, inst, uses));
                }
                _ => {
                    let silent = !opcode.can_load()
                        && !opcode.can_store()
                        && !opcode.can_trap()
                        && !opcode.is_call()
                        && !opcode.is_branch()
                        && !opcode.is_terminator()
                        && !opcode.other_side_effects();
                    if !silent {
                        self.barrier(&mut found.runs);
                    }
                }
            }
        }
        self.flush(&mut found.runs);
    }

    fn next_order(&mut self) -> usize {
        self.order += 1;
        self.order
    }

    /// An instruction no store and no load waits past.
    fn barrier(&mut self, found: &mut Vec<Run>) {
        self.flush(found);
        self.reads.clear();
        self.writers.clear();
        self.forgotten = self.next_order();
    }

    fn load(&mut self, inst: Inst, location: Location, found: &mut Vec<Run>) {
        let func = self.func;
        let clear = self.waiting.iter().all(|store| store.location.apart_from(&location, func));
        if !clear {
            self.flush(found);
        }
        let order = self.next_order();
        let InstructionData::Load { opcode: Opcode::Load, flags, .. } = func.dfg.insts[inst] else {
            return;
        };
        let result = func.dfg.first_result(inst);
        let plain = piece_bytes(func.dfg.value_type(result)).is_some()
            && func.dfg.mem_flags[flags].explicit_endianness() != Some(Endianness::Big);
        if !plain {
            return;
        }
        if self.reads.len() == MOST_TRACKED {
            let (_, oldest) = self.reads.remove(0);
            self.forgotten = self.forgotten.max(oldest.order);
        }
        self.reads.push((result, Read { inst, location, order }));
    }

    fn store(&mut self, inst: Inst, location: Location, parts: Parts, uses: &mut Uses, found: &mut Vec<Run>) {
        let func = self.func;
        let clear = self.waiting.iter().all(|store| store.location.apart_from(&location, func));
        let room = self.waiting.len() < MOST_TRACKED;
        if !(clear && room) {
            self.flush(found);
        }
        let order = self.next_order();
        if self.writers.len() == MOST_TRACKED {
            let oldest = self.writers.remove(0);
            self.forgotten = self.forgotten.max(oldest.order);
        }
        self.writers.push(Writer { order, location: Some(location.clone()) });

        if let Some(source) = self.source(inst, parts, uses) {
            self.waiting.push(Waiting { inst, location, source });
        }
    }

    /// Where the store's value comes from, when the store may be part of a run.
    fn source(&self, inst: Inst, parts: Parts, uses: &mut Uses) -> Option<Source> {
        let func = self.func;
        let InstructionData::Store { opcode: Opcode::Store, args, flags, .. } = func.dfg.insts[inst] else {
            return None;
        };
        let value = func.dfg.resolve_aliases(args[0]);
        let bytes = piece_bytes(func.dfg.value_type(value))?;
        if func.dfg.mem_flags[flags].explicit_endianness() == Some(Endianness::Big) {
            return None;
        }
        let ValueDef::Result(defined, 0) = func.dfg.value_def(value) else {
            return None;
        };
        match func.dfg.insts[defined] {
            InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } if parts.constants => {
                let kept = u64::MAX >> (u64::BITS - 8 * bytes);
                Some(Source::Constant(imm.bits().cast_unsigned() & kept))
            }
            InstructionData::Load { opcode: Opcode::Load, .. } if parts.copies => {
                let offered = !self.barred.contains(&value) && uses.only_stored(func, value);
                self.read(value).filter(|_| offered).map(|read| Source::Loaded(read.clone()))
            }
            InstructionData::Unary { opcode: Opcode::Ireduce, arg } if parts.split => {
                let reduced = func.dfg.resolve_aliases(arg);
                let (whole, skipped) = shifted_right(func, reduced).unwrap_or((reduced, 0));
                Some(Source::Part { whole, skipped })
            }
            _ => None,
        }
    }

    /// The block's load whose result `value` is, when every instruction since is one a load may wait past.
    fn read(&self, value: Value) -> Option<&Read> {
        self.reads.iter().find(|(result, _)| *result == value).map(|(_, read)| read)
    }

    /// Ends the wait of every store: the runs among them are found, and none waits any more.
    fn flush(&mut self, found: &mut Vec<Run>) {
        if self.waiting.len() > 1 {
            let waiting = std::mem::take(&mut self.waiting);
            runs::among(self.func, waiting, &|first, last, reads| self.unchanged_between(first, last, reads), found);
        }
        self.waiting.clear();
    }

    /// Whether nothing between the places `first` and `last` of the block may change what `reads` read: every
    /// writer between them is a store shown to write none of those bytes.
    fn unchanged_between(&self, first: usize, last: usize, reads: &[&Location]) -> bool {
        if first <= self.forgotten {
            return false;
        }
        let between = self.writers.iter().filter(|writer| first < writer.order && writer.order < last);
        between.into_iter().all(|writer| match &writer.location {
            Some(written) => reads.iter().all(|read| written.apart_from(read, self.func)),
            None => false,
        })
    }
}

/// The value and the number of whole bytes it is shifted right by, when `value` is such an unsigned shift by a
/// constant.
fn shifted_right(func: &Function, value: Value) -> Option<(Value, u32)> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return None;
    };
    let InstructionData::Binary { opcode: Opcode::Ushr, args } = func.dfg.insts[inst] else {
        return None;
    };
    let bits = constant(func, args[1])?;
    let whole = func.dfg.resolve_aliases(args[0]);
    let in_range = (0..i64::from(func.dfg.value_type(whole).bits())).contains(&bits);
    let whole_bytes = bits % 8 == 0;
    (in_range && whole_bytes).then_some((whole, (bits / 8) as u32))
}

/// The constant `value` is, when an `iconst` defines it.
fn constant(func: &Function, value: Value) -> Option<i64> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
        _ => None,
    }
}

/// How many bytes a value of the type is in memory, when it is an integer a piece can be: 1, 2, 4 or 8.
fn piece_bytes(ty: Type) -> Option<u32> {
    let whole = ty.is_int() && ty.bytes() <= 8;
    whole.then(|| ty.bytes())
}

#[cfg(test)]
mod tests;
