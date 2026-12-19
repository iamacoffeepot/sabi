//! Promotion of frame slots to SSA values (mem2reg with split fields): the step Cranelift's mid-end has no pass for.
//!
//! rustc_codegen_cranelift keeps a local in a stack slot by its type kind, not its layout (every struct, enum,
//! `Option`, closure, `Range` or slice iterator), and whenever a reference is taken through it. Every access is a
//! `stack_addr` and a plain `load` or `store` with no alias region, which Cranelift's alias analysis treats as a fence
//! for every region, so the mid-end forwards few of those loads and deletes none of those stores; and the lowering puts
//! every slot in the shadow stack in linear memory, which Wasmtime cannot keep in registers. This pass turns a slot
//! into SSA values when nothing but its own loads, stores and copies can see it.
//!
//! **Which slots.** A slot goes when every address of it is used only as the address operand of a plain `load` or
//! `store` (never a stored value, a call argument, or an operand of anything else), or as an end of a `memcpy` or
//! `memmove` of a constant count of at most 64 bytes whose result is unused; each access lies inside the slot, is an
//! integer of at most 64 bits, `f32`, `f64` or a 128-bit vector, and names no big-endian order. An address is a
//! `stack_addr`, an `iadd` of an address and a constant (`survey.rs` says which constants), or a block parameter
//! that every edge passes one same slot and offset, which is how an inlined callee hands back `&mut self.field`.
//!
//! **Pieces.** A slot is cut into pieces, each one variable (`pieces.rs`). Fields that overlap are one piece as
//! wide as the widest, held as an integer; an access that only moves bytes (a struct copied in chunks wider than its
//! fields, a bulk copy) cuts nothing. An access that is not exactly one piece reads the pieces under it joined, or
//! writes its value cut into them (`bits.rs`), and the pass remembers its cuts and joins so that a copy from slot to
//! slot is the fields themselves. A copy between a slot that goes and memory becomes one load or store per piece.
//! A slot with a 128-bit vector access keeps the stricter rules of `vector.rs`.
//!
//! **Values.** Block parameters go at the iterated dominance frontier of a piece's stores where it is live (pruned
//! SSA), and values are renamed down the dominator tree. A read with no reaching write reads zero: the slot held
//! whatever the shadow stack held, and reading memory that was never written is undefined behaviour in Rust. A write
//! of part of a piece reads the piece, so the rest keeps its value. A slot that no instruction names at all goes
//! too, so a function whose slots all go has no frame.
//!
//! **Again.** A slot whose address is stored into a slot that goes (a closure environment, an adapter holding
//! `&mut inner`) is seen through only once that slot is values, so promotion repeats while a round wrote a slot
//! address into a piece, a few times at most.
//!
//! The function is left as it is when two branch instructions share one jump table (an argument added through one
//! would reach the other) or when a piece would need a parameter on the entry block.
//!
//! **Parts.** Six parts of the above each have a switch of their own ([`Parts`]): split fields, chunk copies, bulk
//! copies, addresses through block parameters, constant indices and the repeat rounds. A part that is off makes
//! the survey or the cutting refuse what the part would have taken, so the slot stays in memory; nothing else
//! changes. A seventh switch, whole words, takes and leaves no slot: it only chooses between two cuttings. With all six off the pass promotes the slots it did before fields were split: those whose accesses
//! agree in offset and type or do not overlap, reached by `stack_addr` and `iadd` of an `iconst`, in one round.

mod bits;
mod diverging;
mod left;
mod pieces;
mod ssa;
mod survey;
#[cfg(test)]
mod tests;
mod vector;

pub(super) use left::{Between, Callee, Kept, Reason, between_calls, left_in_memory};
#[allow(unused_imports, reason = "for inline.rs, once the inlining seat's allowance lands")]
pub(super) use survey::pinned_by_calls;

use super::switches::{Switch, Switches};
use bits::{Held, Piece, Slices};
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::{EntitySet, PrimaryMap};
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{
    Block, ConstantData, Function, Inst, InstBuilder, InstructionData, JumpTable, MemFlagsData, Opcode, StackSlot,
    Type, Value, ValueDef, types,
};
use diverging::Cold;
use pieces::Uses;
use ssa::{Sets, index};
use std::collections::{BTreeMap, BTreeSet};
use survey::{Access, Bulk, End, Place, Survey};
use vector::{cast, copied_whole, read_lane, view_of};

/// The most rounds of promotion one function gets.
const ROUNDS: usize = 4;

/// How many slots along a chain of copies what is known of some bytes in one slot is carried to the others.
const CHAIN: usize = 8;

/// The separable parts of the pass, each on unless the unit turned it off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Parts {
    /// Fields that overlap are one piece, cut and joined. Off, they keep the slot.
    pub(super) split: bool,
    /// An access that only moves bytes cuts no piece. Off, every access is a field.
    pub(super) chunks: bool,
    /// A small `memcpy` or `memmove` at a slot is values. Off, it is a call that holds the slot's address.
    pub(super) bulk: bool,
    /// A block parameter passed one same slot address on every edge is that address. Off, passing an address to a
    /// block keeps the slot.
    pub(super) carried: bool,
    /// An offset or a count is followed through sums, products and shifts of constants. Off, only an `iconst` is a
    /// constant.
    pub(super) index: bool,
    /// Promotion repeats while a round wrote a slot address into a piece. Off, one round.
    pub(super) rounds: bool,
    /// A word that arrives whole from memory and that nothing narrower is loaded from is one piece. Off, it is cut
    /// at the fields written into it. The same slots go either way.
    pub(super) words: bool,
    /// A slot whose address goes only to calls that never return is copied for each such call, so that it goes.
    /// Off, such a slot stays in memory.
    pub(super) diverging: bool,
    /// The same for a slot the function touches only in the blocks of those calls. Off, such a slot stays in
    /// memory, and a function whose only such slots are those is not rewritten for them.
    pub(super) diverging_cold: bool,
}

impl Parts {
    /// Every part on: what a unit that names no switch gets, and the parts that are off unless named besides.
    pub(super) const ALL: Self = Self {
        split: true,
        chunks: true,
        bulk: true,
        carried: true,
        index: true,
        rounds: true,
        words: true,
        diverging: true,
        diverging_cold: true,
    };

    /// The parts a unit's switches leave on.
    pub(super) const fn of(switches: Switches) -> Self {
        Self {
            split: switches.on(Switch::PromoteSplit),
            chunks: switches.on(Switch::PromoteChunks),
            bulk: switches.on(Switch::PromoteBulk),
            carried: switches.on(Switch::PromoteCarried),
            index: switches.on(Switch::PromoteIndex),
            rounds: switches.on(Switch::PromoteRounds),
            words: switches.on(Switch::PromoteWords),
            diverging: switches.on(Switch::PromoteDiverging),
            diverging_cold: switches.on(Switch::PromoteDivergingCold),
        }
    }
}

/// What the pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Promoted {
    /// Slots taken out of the frame, dead ones included.
    pub(super) slots: usize,
    /// Loads, stores and bulk copies replaced by values.
    pub(super) accesses: usize,
}

/// How an access sees the pieces under it.
#[derive(Clone, Copy)]
pub(super) enum View {
    /// As one piece, in the piece's own type.
    Whole,
    /// As one vector piece in another 128-bit vector type: the same bytes, bitcast.
    Cast,
    /// As lane `index` of a vector piece's bytes seen as `lanes`: a scalar inside a vector piece.
    Lane { lanes: Type, index: u8 },
    /// As bytes of one piece or several, cut or joined.
    Range,
}

/// One slot that goes: its pieces in offset order, which are the variables from `first` on.
struct Laid {
    first: usize,
    pieces: Vec<(i64, Type)>,
}

impl Laid {
    /// The positions of the pieces that overlap bytes `from..to`.
    fn overlapping(&self, from: i64, to: i64) -> std::ops::Range<usize> {
        let start = self.pieces.partition_point(|&(offset, ty)| offset + i64::from(ty.bytes()) <= from);
        let end = self.pieces.partition_point(|&(offset, _)| offset < to);
        start..end.max(start)
    }
}

/// The variables one access of a slot that goes reads or writes, `count` of them from `first`, and how.
#[derive(Clone, Copy)]
struct Touch {
    view: View,
    first: usize,
    count: usize,
}

/// What one round did, and whether another could do more.
struct Round {
    promoted: Promoted,
    again: bool,
}

/// The tables a round works in, kept from one round to the next and from one function to the next
/// (`scratch.rs`). A round computes each anew before it reads it, so what an earlier round left is never read.
pub(super) struct Scratch {
    cfg: ControlFlowGraph,
    domtree: DominatorTree,
    /// The instructions a round has an entry for: an access of a slot that goes, a bulk copy, or a wide load to
    /// make in pieces. Nearly every instruction of a function is none of them, and is known as such by one bit
    /// here, without a search of the round's maps.
    entered: EntitySet<Inst>,
    /// The `iadd`s that only compute a slot address, as the survey's `derived` has them: the same one bit.
    derived: EntitySet<Inst>,
}

impl Default for Scratch {
    /// Tables that hold nothing yet: making them allocates nothing.
    fn default() -> Self {
        Self {
            cfg: ControlFlowGraph::new(),
            domtree: DominatorTree::new(),
            entered: EntitySet::new(),
            derived: EntitySet::new(),
        }
    }
}

/// Promotes every slot of the function that the rules above allow, with the parts the unit's switches leave on.
/// Returns what it did; nothing when it changed nothing. It works in `scratch`, whatever that held before.
pub(super) fn promote(func: &mut Function, switches: Switches, scratch: &mut Scratch) -> Promoted {
    promote_parts(func, Parts::of(switches), scratch)
}

/// Promotes every slot of the function that the rules allow with only `parts` on.
fn promote_parts(func: &mut Function, parts: Parts, scratch: &mut Scratch) -> Promoted {
    let rounds = if parts.rounds {
        ROUNDS
    } else {
        1
    };
    let cold = if parts.diverging_cold {
        Cold::Copied
    } else {
        Cold::Left
    };
    let mut copies = if parts.diverging {
        Copies::Make(cold)
    } else {
        Copies::Leave
    };

    let mut total = Promoted::default();
    for _ in 0..rounds {
        let round = promote_once(func, parts, copies, scratch);
        copies = Copies::Leave;
        total.slots += round.promoted.slots;
        total.accesses += round.promoted.accesses;
        if !round.again {
            break;
        }
    }
    total
}

/// What a round does for the calls that never return.
#[derive(Clone, Copy)]
enum Copies {
    /// Gives each its copy of the slots only such calls take: the first round, with the part on.
    Make(Cold),
    /// Leaves them: a later round, whose such calls already have their copies, or the part off.
    Leave,
}

fn promote_once(func: &mut Function, parts: Parts, copies: Copies, scratch: &mut Scratch) -> Round {
    let nothing = Round { promoted: Promoted::default(), again: false };
    let Some(entry) = func.layout.entry_block() else {
        return nothing;
    };
    if func.sized_stack_slots.is_empty() || shares_a_jump_table(func) {
        return nothing;
    }

    let survey = surveyed(func, parts, copies);
    let laid = lay_out(func, &survey, parts);
    if laid.is_empty() {
        return nothing;
    }
    let pieces: Vec<(i64, Type)> = laid.values().flat_map(|slot| slot.pieces.iter().copied()).collect();
    let touches = touches(&survey, &laid);
    let splits = planned_splits(func, &survey, &laid, &touches);

    let Scratch { cfg, domtree, entered, derived } = scratch;
    cfg.compute(func);
    domtree.compute(func, cfg);
    let (cfg, domtree) = (&*cfg, &*domtree);
    entered.clear();
    entered.ensure_capacity(func.dfg.num_insts());
    for &inst in touches.keys().chain(survey.bulk.keys()).chain(splits.keys()) {
        entered.insert(inst);
    }
    derived.clear();
    derived.ensure_capacity(func.dfg.num_insts());
    for &inst in survey.derived.keys() {
        derived.insert(inst);
    }
    let (entered, derived) = (&*entered, &*derived);

    // Per block: the variables it writes, and those it reads before writing them.
    let blocks = func.dfg.num_blocks();
    let mut written = Sets::new(blocks, pieces.len());
    let mut exposed = Sets::new(blocks, pieces.len());
    let mut read = vec![false; pieces.len()];
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block).filter(|&inst| entered.contains(inst)) {
            effects(inst, &survey, &laid, &touches, &pieces, |variable, reads, writes| {
                read[variable] |= reads;
                if reads && !written.contains(block, variable) {
                    exposed.insert(block, variable);
                }
                if writes {
                    written.insert(block, variable);
                }
            });
        }
    }
    let live = ssa::liveness(domtree, cfg, &written, &exposed);
    let parameters = ssa::parameters(func, cfg, domtree, pieces.len(), &written, &live);
    if !parameters[index(entry)].is_empty() {
        return nothing;
    }

    // Zeros for reads with no reaching write, at the top of the entry block: one per type that needs one.
    let any_unreachable = func.layout.blocks().any(|block| !domtree.is_reachable(block));
    let mut zeros: Vec<(Type, Value)> = Vec::new();
    let mut cursor = FuncCursor::new(func).at_first_insertion_point(entry);
    for (variable, &(_, ty)) in pieces.iter().enumerate() {
        let needed = any_unreachable || live.contains(entry, variable);
        let made = zeros.iter().any(|(known, _)| *known == ty);
        if needed && !made {
            zeros.push((ty, zero(&mut cursor, ty)));
        }
    }
    let func = cursor.func;
    let zero_of = |(_, ty): &(i64, Type)| zeros.iter().find(|(known, _)| known == ty).map(|(_, value)| *value);
    let initial: Vec<Option<Value>> = pieces.iter().map(zero_of).collect();

    // The parameters, made in layout order so that value numbers depend on nothing but the function.
    let mut parameter_values: Vec<Vec<Value>> = vec![Vec::new(); blocks];
    let layout: Vec<Block> = func.layout.blocks().collect();
    for &block in &layout {
        for &variable in &parameters[index(block)] {
            parameter_values[index(block)].push(func.dfg.append_block_param(block, pieces[variable].1));
        }
    }

    // Rename down the dominator tree, undoing a block's writes when its subtree is done; then the unreachable
    // blocks, each from zero.
    let split_stores: BTreeMap<Inst, Inst> = splits.iter().map(|(&load, &store)| (store, load)).collect();
    let mut rewrite = Rewrite {
        survey: &survey,
        laid: &laid,
        touches: &touches,
        entered,
        derived,
        splits: &splits,
        split_stores: &split_stores,
        pieces: &pieces,
        read: &read,
        parameters: &parameters,
        parameter_values: &parameter_values,
        current: initial.clone(),
        log: Vec::new(),
        slices: Slices::default(),
        moved: BTreeSet::new(),
        split: BTreeSet::new(),
        removed: 0,
        again: false,
    };
    let mut steps = vec![Step::Enter(entry)];
    while let Some(step) = steps.pop() {
        match step {
            Step::Leave(mark) => rewrite.undo(mark),
            Step::Enter(block) => {
                steps.push(Step::Leave(rewrite.log.len()));
                rewrite.block(func, block);
                steps.extend(domtree.children(block).map(Step::Enter));
            }
        }
    }
    for &block in layout.iter().filter(|block| !domtree.is_reachable(**block)) {
        rewrite.current.clone_from(&initial);
        rewrite.block(func, block);
    }
    let Rewrite { removed, again, .. } = rewrite;

    drop_carried(func, cfg, &survey, &laid);
    drop_slots(func, &laid);
    Round { promoted: Promoted { slots: laid.len(), accesses: removed }, again }
}

/// The survey a round works from: of the function as it is, or, when the calls that never return were given
/// copies, of the function with them. Only a function that got a copy is surveyed twice.
fn surveyed(func: &mut Function, parts: Parts, copies: Copies) -> Survey {
    let survey = survey::survey(func, parts);
    let copied = match copies {
        Copies::Make(cold) => diverging::redirect(func, &survey, cold),
        Copies::Leave => 0,
    };
    if copied == 0 {
        return survey;
    }
    survey::survey(func, parts)
}

/// A step of the walk down the dominator tree.
enum Step {
    Enter(Block),
    /// Undo the writes logged since the log was this long.
    Leave(usize),
}

/// Cuts every slot whose address stays inside the function into pieces; a slot that cannot be cut stays in memory.
fn lay_out(func: &Function, survey: &Survey, parts: Parts) -> BTreeMap<StackSlot, Laid> {
    let uses = uses_of(func, survey, parts);
    let mut laid = BTreeMap::new();
    let mut first = 0;
    for (slot, uses) in &uses {
        let Some(pieces) = pieces::pieces(uses, parts) else {
            continue;
        };
        let pieces: Vec<(i64, Type)> = pieces.into_iter().collect();
        let count = pieces.len();
        laid.insert(*slot, Laid { first, pieces });
        first += count;
    }
    laid
}

/// What the function does with each slot whose address stays inside it.
fn uses_of(func: &Function, survey: &Survey, parts: Parts) -> BTreeMap<StackSlot, Uses> {
    let mut uses: BTreeMap<StackSlot, Uses> = BTreeMap::new();
    for (slot, _) in func.sized_stack_slots.iter() {
        if !survey.escapes.contains_key(&slot) {
            uses.insert(slot, Uses::default());
        }
    }
    let stays = |place: Place| survey.escapes.contains_key(&place.slot);
    for inst in &survey.order {
        let access = survey.accesses[inst];
        let Some(slot) = uses.get_mut(&access.place.slot) else {
            continue;
        };
        let list = if access.moves {
            &mut slot.moves
        } else {
            &mut slot.fields
        };
        list.push((access.place.offset, access.ty));
        let range = (access.place.offset, access.place.offset + i64::from(access.ty.bytes()));
        if !access.store {
            slot.loads.insert(range);
        }
        // A slot whose address gets out stays in memory, so a chunk loaded from it comes from memory too.
        let copied_in = access.store && access.moves;
        if !copied_in {
            continue;
        }
        let from_a_slot_that_may_go = source_of(func, survey, *inst).is_some_and(|source| !stays(source.place));
        if !from_a_slot_that_may_go {
            slot.arrivals.insert(range);
        }
    }
    for copy in survey.bulk.values() {
        for end in [copy.to, copy.from] {
            if let End::Slot(place) = end
                && let Some(slot) = uses.get_mut(&place.slot)
            {
                slot.bulk.push((place.offset, copy.bytes));
            }
        }
        let from_memory = match copy.from {
            End::Memory => true,
            End::Slot(place) => stays(place),
        };
        if let End::Slot(to) = copy.to
            && from_memory
            && let Some(slot) = uses.get_mut(&to.slot)
        {
            slot.arrivals.insert((to.offset, to.offset + copy.bytes));
        }
    }
    if parts.words {
        share_along_copies(func, survey, &mut uses);
    }
    uses
}

/// The access that loaded from a slot the value this store writes, when the store only moves that value.
fn source_of(func: &Function, survey: &Survey, store: Inst) -> Option<Access> {
    let InstructionData::Store { args: [value, _], .. } = func.dfg.insts[store] else {
        return None;
    };
    let load = survey::loaded_by(func, func.dfg.resolve_aliases(value))?;
    survey.accesses.get(&load).copied()
}

/// Gives each slot the loads and the arrivals of the slots its bytes are copied to and from: where a chunk or a
/// bulk copy moves bytes of one slot into another, what is known of the bytes at one end is known of them at the
/// other. The whole-word rule of `pieces.rs` then cuts both slots alike, so the copy between them costs nothing
/// and a field read after it is still the value written, never a cut of a word. A chain of copies is followed
/// [`CHAIN`] slots; a longer one only costs the cheaper cutting, since any cutting is rewritten correctly.
fn share_along_copies(func: &Function, survey: &Survey, uses: &mut BTreeMap<StackSlot, Uses>) {
    if uses.is_empty() {
        return;
    }

    // Only a copy between two slots that may go carries anything: `carry` reads one end and writes the other.
    let both_may_go = |from: Place, to: Place| uses.contains_key(&from.slot) && uses.contains_key(&to.slot);
    let mut copies: Vec<(Place, Place, i64)> = Vec::new();
    for (&store, access) in &survey.accesses {
        let copied_in = access.store && access.moves;
        if !copied_in {
            continue;
        }
        if !uses.contains_key(&access.place.slot) {
            continue;
        }
        if let Some(source) = source_of(func, survey, store)
            && both_may_go(source.place, access.place)
        {
            copies.push((source.place, access.place, i64::from(access.ty.bytes())));
        }
    }
    for copy in survey.bulk.values() {
        if let (End::Slot(from), End::Slot(to)) = (copy.from, copy.to)
            && both_may_go(from, to)
        {
            copies.push((from, to, copy.bytes));
        }
    }
    if copies.is_empty() {
        return;
    }

    for _ in 0..CHAIN {
        let mut grew = false;
        for &(from, to, bytes) in &copies {
            grew |= carry(uses, from, to, bytes);
            grew |= carry(uses, to, from, bytes);
        }
        if !grew {
            break;
        }
    }
}

/// Adds to the slot at `to` the loads and arrivals of the `bytes` bytes at `from`, at the offsets `to` has those
/// bytes at. Returns whether it added any.
fn carry(uses: &mut BTreeMap<StackSlot, Uses>, from: Place, to: Place, bytes: i64) -> bool {
    let Some(source) = uses.get(&from.slot) else {
        return false;
    };
    let moved = |ranges: &BTreeSet<(i64, i64)>| -> Vec<(i64, i64)> {
        let shift = to.offset - from.offset;
        let clipped = ranges.iter().map(|&(start, end)| (start.max(from.offset), end.min(from.offset + bytes)));
        clipped.filter(|&(start, end)| start < end).map(|(start, end)| (start + shift, end + shift)).collect()
    };
    let loads = moved(&source.loads);
    let arrivals = moved(&source.arrivals);
    let Some(target) = uses.get_mut(&to.slot) else {
        return false;
    };
    let mut grew = false;
    for range in loads {
        grew |= target.loads.insert(range);
    }
    for range in arrivals {
        grew |= target.arrivals.insert(range);
    }
    grew
}

/// How each access of a slot that goes sees its pieces.
fn touches(survey: &Survey, laid: &BTreeMap<StackSlot, Laid>) -> BTreeMap<Inst, Touch> {
    let mut touches = BTreeMap::new();
    for (&inst, access) in &survey.accesses {
        let Some(slot) = laid.get(&access.place.slot) else {
            continue;
        };
        let offset = access.place.offset;
        let has_vector = slot.pieces.iter().any(|(_, ty)| ty.is_vector());
        let touch = if has_vector {
            // The last piece that starts at or before the access: the vector it lies in, or its own piece.
            let position = slot.pieces.partition_point(|&(start, _)| start <= offset) - 1;
            let (start, piece) = slot.pieces[position];
            let view = if piece.is_vector() {
                view_of(piece, offset - start, access.ty)
                    .expect("a vector slot is laid out only when every access is a view")
            } else {
                View::Whole
            };
            Touch { view, first: slot.first + position, count: 1 }
        } else {
            let under = slot.overlapping(offset, offset + i64::from(access.ty.bytes()));
            let exact = under.len() == 1 && slot.pieces[under.start] == (offset, access.ty);
            let view = if exact {
                View::Whole
            } else {
                View::Range
            };
            Touch { view, first: slot.first + under.start, count: under.len() }
        };
        touches.insert(inst, touch);
    }
    touches
}

/// The wide loads from memory to make piece by piece, each with the store that is its only use: a struct copied
/// into a slot that goes in chunks wider than its fields.
fn planned_splits(
    func: &Function,
    survey: &Survey,
    laid: &BTreeMap<StackSlot, Laid>,
    touches: &BTreeMap<Inst, Touch>,
) -> BTreeMap<Inst, Inst> {
    let mut splits = BTreeMap::new();
    for (&store, touch) in touches {
        let access = survey.accesses[&store];
        let several = touch.count > 1 && matches!(touch.view, View::Range);
        let wanted = access.store && access.moves && access.ty.is_int() && several;
        if !wanted {
            continue;
        }
        let InstructionData::Store { args: [value, _], .. } = func.dfg.insts[store] else {
            continue;
        };
        let value = func.dfg.resolve_aliases(value);
        let Some(load) = survey::loaded_by(func, value) else {
            continue;
        };
        let slot = &laid[&access.place.slot];
        let end = access.place.offset + i64::from(access.ty.bytes());
        let under = &slot.pieces[touch.first - slot.first..touch.first - slot.first + touch.count];
        let inside =
            under.iter().all(|&(offset, ty)| offset >= access.place.offset && offset + i64::from(ty.bytes()) <= end);
        let from_memory = !touches.contains_key(&load);
        let used_once = survey.uses(value) == 1;
        if inside && from_memory && used_once {
            splits.insert(load, store);
        }
    }
    splits
}

/// Calls `visit` with each variable an instruction reads or writes, as (variable, reads its value before, writes
/// it): reads first.
fn effects(
    inst: Inst,
    survey: &Survey,
    laid: &BTreeMap<StackSlot, Laid>,
    touches: &BTreeMap<Inst, Touch>,
    pieces: &[(i64, Type)],
    mut visit: impl FnMut(usize, bool, bool),
) {
    if let Some(touch) = touches.get(&inst) {
        let access = survey.accesses[&inst];
        let end = access.place.offset + i64::from(access.ty.bytes());
        for (variable, &(offset, ty)) in pieces.iter().enumerate().skip(touch.first).take(touch.count) {
            let covered = offset >= access.place.offset && offset + i64::from(ty.bytes()) <= end;
            // A lane write, and a write of part of a piece, keep the rest of the piece: they read it too.
            let whole = match touch.view {
                View::Whole | View::Cast => true,
                View::Lane { .. } => false,
                View::Range => covered,
            };
            let reads = !access.store || !whole;
            visit(variable, reads, access.store);
        }
        return;
    }
    let Some(copy) = survey.bulk.get(&inst) else {
        return;
    };
    for (end, writes) in [(copy.from, false), (copy.to, true)] {
        if let End::Slot(place) = end
            && let Some(slot) = laid.get(&place.slot)
        {
            for position in slot.overlapping(place.offset, place.offset + copy.bytes) {
                visit(slot.first + position, !writes, writes);
            }
        }
    }
}

/// The renaming walk: the value each variable holds where the walk is, and what the pass made on the way.
struct Rewrite<'a> {
    survey: &'a Survey,
    laid: &'a BTreeMap<StackSlot, Laid>,
    touches: &'a BTreeMap<Inst, Touch>,
    /// The keys of `touches`, of the survey's bulk copies and of `splits`, and the keys of the survey's `derived`
    /// ([`Scratch`]).
    entered: &'a EntitySet<Inst>,
    derived: &'a EntitySet<Inst>,
    /// Wide loads from memory to make piece by piece, by load and by the store that uses each.
    splits: &'a BTreeMap<Inst, Inst>,
    split_stores: &'a BTreeMap<Inst, Inst>,
    /// Each variable's offset in its slot and its type.
    pieces: &'a [(i64, Type)],
    /// Whether anything in the function reads each variable: one nothing reads needs no value.
    read: &'a [bool],
    parameters: &'a [Vec<usize>],
    parameter_values: &'a [Vec<Value>],
    /// The value of each variable here. `None` where no write reaches and nothing reads it: a lookup that misses.
    current: Vec<Option<Value>>,
    /// The values the walk replaced, to put back when it leaves the block that replaced them.
    log: Vec<(usize, Option<Value>)>,
    slices: Slices,
    /// The values joined for loads that only move bytes: a store of one to memory stores its pieces.
    moved: BTreeSet<Value>,
    /// The planned wide loads the walk has made in pieces.
    split: BTreeSet<Inst>,
    removed: usize,
    again: bool,
}

impl Rewrite<'_> {
    fn set(&mut self, variable: usize, value: Value) {
        self.log.push((variable, self.current[variable]));
        self.current[variable] = Some(value);
    }

    fn undo(&mut self, mark: usize) {
        while self.log.len() > mark {
            let (variable, value) = self.log.pop().expect("the log is longer than the mark");
            self.current[variable] = value;
        }
    }

    /// The value a variable holds here: one that is read has a reaching write or a zero.
    fn value(&self, variable: usize) -> Value {
        self.current[variable].expect("a variable that is read has a value")
    }

    /// The pieces under a read, with their values.
    fn held(&self, first: usize, count: usize) -> Vec<Held> {
        (first..first + count)
            .map(|variable| Held { offset: self.pieces[variable].0, value: self.value(variable) })
            .collect()
    }

    fn block(&mut self, func: &mut Function, block: Block) {
        let parameters = self.parameters;
        let values = self.parameter_values;
        for (&variable, &value) in parameters[index(block)].iter().zip(&values[index(block)]) {
            self.set(variable, value);
        }
        let instructions: Vec<Inst> = func.layout.block_insts(block).collect();
        for inst in instructions {
            self.instruction(func, inst);
        }
    }

    fn instruction(&mut self, func: &mut Function, inst: Inst) {
        if self.entered.contains(inst) && self.entry(func, inst) {
            return;
        }
        if self.store_pieces(func, inst) {
            return;
        }
        let names = match func.dfg.insts[inst] {
            InstructionData::StackAddr { stack_slot, .. } => Some(stack_slot),
            _ if self.derived.contains(inst) => self.survey.derived.get(&inst).copied(),
            _ => None,
        };
        let address_gone = names.is_some_and(|slot| self.laid.contains_key(&slot));
        if address_gone {
            func.layout.remove_inst(inst);
            return;
        }
        let dfg = &mut func.dfg;
        for call in dfg.insts[inst].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables) {
            let target = call.block(&dfg.value_lists);
            for &variable in &self.parameters[index(target)] {
                let value = self.current[variable].expect("a live variable has a value on every edge");
                call.append_argument(value, &mut dfg.value_lists);
            }
        }
    }

    /// Rewrites an instruction the round has an entry for. Returns whether that was all there is to do at it: a
    /// bulk copy that stays a call is still to be looked at as any other instruction.
    fn entry(&mut self, func: &mut Function, inst: Inst) -> bool {
        if let Some(&touch) = self.touches.get(&inst) {
            let access = self.survey.accesses[&inst];
            if access.store {
                self.store(func, inst, access, touch);
            } else {
                self.load(func, inst, access, touch);
            }
            func.layout.remove_inst(inst);
            self.removed += 1;
            return true;
        }
        if let Some(&copy) = self.survey.bulk.get(&inst)
            && self.copy(func, inst, copy)
        {
            return true;
        }
        if let Some(&store) = self.splits.get(&inst) {
            self.load_pieces(func, inst, store);
            return true;
        }
        false
    }

    fn store(&mut self, func: &mut Function, inst: Inst, access: Access, touch: Touch) {
        let InstructionData::Store { args: [value, _], .. } = func.dfg.insts[inst] else {
            unreachable!("a store access is a store")
        };
        let value = func.dfg.resolve_aliases(value);
        self.again |= self.survey.address.contains_key(&value);
        let piece_type = self.pieces[touch.first].1;
        let mut cursor = FuncCursor::new(func).at_inst(inst);
        match touch.view {
            View::Whole => self.set(touch.first, value),
            View::Cast => {
                let written = cast(&mut cursor, piece_type, value);
                self.set(touch.first, written);
            }
            View::Lane { lanes, index } => {
                let held = cast(&mut cursor, lanes, self.value(touch.first));
                let replaced = cursor.ins().insertlane(held, value, index);
                let whole = copied_whole(cursor.func, replaced).unwrap_or(replaced);
                let written = cast(&mut cursor, piece_type, whole);
                self.set(touch.first, written);
            }
            View::Range => {
                let under: Vec<Piece> = (touch.first..touch.first + touch.count)
                    .map(|variable| Piece { offset: self.pieces[variable].0, ty: self.pieces[variable].1 })
                    .collect();
                let whole = bits::integer(&mut cursor, value);
                let current = &self.current;
                let old =
                    |position: usize| current[touch.first + position].expect("a piece written in part is read first");
                let written = self.slices.write(&mut cursor, &under, access.place.offset, whole, old);
                for (position, new) in written.into_iter().enumerate() {
                    self.set(touch.first + position, new);
                }
                // A wide load made in pieces for this store alone has no use left.
                let made = self.split_stores.get(&inst).filter(|load| self.split.contains(load));
                if let Some(&load) = made {
                    cursor.func.layout.remove_inst(load);
                }
            }
        }
    }

    fn load(&mut self, func: &mut Function, inst: Inst, access: Access, touch: Touch) {
        let result = func.dfg.first_result(inst);
        let result_type = func.dfg.value_type(result);
        let mut cursor = FuncCursor::new(func).at_inst(inst);
        let read = match touch.view {
            View::Whole => self.value(touch.first),
            View::Cast => cast(&mut cursor, result_type, self.value(touch.first)),
            View::Lane { lanes, index } => {
                let held = cast(&mut cursor, lanes, self.value(touch.first));
                read_lane(&mut cursor, held, index)
            }
            View::Range => {
                let held = self.held(touch.first, touch.count);
                let whole = self.slices.read(&mut cursor, &held, access.place.offset, result_type.as_int());
                if access.moves {
                    self.moved.insert(whole);
                }
                cast(&mut cursor, result_type, whole)
            }
        };
        cursor.func.dfg.clear_results(inst);
        cursor.func.dfg.change_to_alias(result, read);
    }

    /// Turns a bulk copy with an end in a slot that goes into values: from slot to slot the pieces themselves, and
    /// between a slot and memory one load or store per piece. Returns whether it did; a copy between two slots that
    /// stay is left a call.
    fn copy(&mut self, func: &mut Function, inst: Inst, copy: Bulk) -> bool {
        let laid = self.laid;
        let going = |end: End| match end {
            End::Slot(place) => laid.get(&place.slot).map(|slot| (place, slot)),
            End::Memory => None,
        };
        let &[to_address, from_address, _] = func.dfg.inst_args(inst) else {
            unreachable!("a bulk copy has three arguments")
        };
        let mut cursor = FuncCursor::new(func).at_inst(inst);
        match (going(copy.to), going(copy.from)) {
            (None, None) => return false,
            (Some((to, target)), Some((from, source))) => {
                let under = source.overlapping(from.offset, from.offset + copy.bytes);
                let held = self.held(source.first + under.start, under.len());
                let mut written = Vec::new();
                for position in target.overlapping(to.offset, to.offset + copy.bytes) {
                    let (offset, ty) = target.pieces[position];
                    let read = self.slices.read(&mut cursor, &held, from.offset + (offset - to.offset), ty.as_int());
                    written.push((target.first + position, cast(&mut cursor, ty, read)));
                }
                for (variable, value) in written {
                    self.set(variable, value);
                }
            }
            (None, Some((from, source))) => {
                for position in source.overlapping(from.offset, from.offset + copy.bytes) {
                    let (offset, _) = source.pieces[position];
                    let value = self.value(source.first + position);
                    cursor.ins().store(MemFlagsData::new(), value, to_address, distance(offset - from.offset));
                }
            }
            (Some((to, target)), None) => {
                let read = self.read;
                let wanted = target
                    .overlapping(to.offset, to.offset + copy.bytes)
                    .filter(|&position| read[target.first + position]);
                for position in wanted {
                    let (offset, ty) = target.pieces[position];
                    let value = cursor.ins().load(ty, MemFlagsData::new(), from_address, distance(offset - to.offset));
                    self.set(target.first + position, value);
                }
            }
        }
        cursor.func.layout.remove_inst(inst);
        self.removed += 1;
        true
    }

    /// Makes a wide load from memory piece by piece, as the store that is its only use will cut it: the wide load
    /// stays until that store is rewritten.
    fn load_pieces(&mut self, func: &mut Function, load: Inst, store: Inst) {
        let touch = self.touches[&store];
        let access = self.survey.accesses[&store];
        let InstructionData::Load { arg, offset, .. } = func.dfg.insts[load] else {
            unreachable!("a planned split is a plain load")
        };
        let flags = func.dfg.insts[load].memflags_data(&func.dfg).unwrap_or(MemFlagsData::new());
        let wide = func.dfg.first_result(load);
        let mut cursor = FuncCursor::new(func).at_inst(load);
        let mut parts = Vec::with_capacity(touch.count);
        for variable in touch.first..touch.first + touch.count {
            let (piece_offset, ty) = self.pieces[variable];
            let delta = piece_offset - access.place.offset;
            // A piece nothing reads is not loaded: a zero stands for it.
            let loaded = if self.read[variable] {
                cursor.ins().load(ty, piece_flags(flags, delta, ty), arg, i32::from(offset) + distance(delta))
            } else {
                zero(&mut cursor, ty)
            };
            let part = bits::integer(&mut cursor, loaded);
            parts.push((u32::try_from(delta * 8).expect("a piece inside a wide load"), part));
        }
        self.slices.joined_from(wide, parts);
        self.split.insert(load);
    }

    /// Stores to memory a value the pass joined only to move it, piece by piece. Returns whether the instruction was
    /// such a store.
    fn store_pieces(&mut self, func: &mut Function, inst: Inst) -> bool {
        if self.moved.is_empty() {
            return false;
        }
        let InstructionData::Store { opcode: Opcode::Store, args: [value, address], offset, .. } = func.dfg.insts[inst]
        else {
            return false;
        };
        let value = func.dfg.resolve_aliases(value);
        let parts = self.slices.parts(value).filter(|_| self.moved.contains(&value));
        let Some(parts) = parts.map(<[(u32, Value)]>::to_vec) else {
            return false;
        };
        let flags = func.dfg.insts[inst].memflags_data(&func.dfg).unwrap_or(MemFlagsData::new());
        let mut cursor = FuncCursor::new(func).at_inst(inst);
        for (at, part) in parts {
            let ty = cursor.func.dfg.value_type(part);
            let delta = i64::from(at / 8);
            cursor.ins().store(piece_flags(flags, delta, ty), part, address, i32::from(offset) + distance(delta));
        }
        cursor.func.layout.remove_inst(inst);
        true
    }
}

/// The flags of one piece of a wider access `delta` bytes into it: it traps no more than the wide access did, and
/// is aligned when the wide one was and the piece sits at a multiple of its own size.
fn piece_flags(wide: MemFlagsData, delta: i64, ty: Type) -> MemFlagsData {
    let mut flags = MemFlagsData::new();
    if wide.notrap() {
        flags.set_notrap();
    }
    let aligned = wide.aligned() && delta % i64::from(ty.bytes()) == 0;
    if aligned {
        flags.set_aligned();
    }
    flags
}

/// A distance inside a slot or a bulk copy as an access offset.
fn distance(bytes: i64) -> i32 {
    i32::try_from(bytes).expect("a distance inside a frame slot")
}

/// Takes out the block parameters that carried the address of a slot that went, with the arguments passed to them.
fn drop_carried(func: &mut Function, cfg: &ControlFlowGraph, survey: &Survey, laid: &BTreeMap<StackSlot, Laid>) {
    let mut gone: BTreeMap<Block, Vec<(usize, Value)>> = BTreeMap::new();
    for &(parameter, slot) in &survey.carried {
        let ValueDef::Param(block, position) = func.dfg.value_def(parameter) else {
            unreachable!("a carried address is a block parameter")
        };
        if laid.contains_key(&slot) {
            gone.entry(block).or_default().push((position, parameter));
        }
    }
    for (block, mut parameters) in gone {
        // Last first, so that the positions of the others hold.
        parameters.sort_unstable_by_key(|&(position, _)| std::cmp::Reverse(position));
        let branches: Vec<Inst> = cfg.pred_iter(block).map(|predecessor| predecessor.inst).collect();
        for inst in branches {
            let dfg = &mut func.dfg;
            for call in dfg.insts[inst].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables) {
                let enters = call.block(&dfg.value_lists) == block;
                if enters {
                    for &(position, _) in &parameters {
                        call.remove(position, &mut dfg.value_lists);
                    }
                }
            }
        }
        for (_, parameter) in parameters {
            func.dfg.remove_block_param(parameter);
        }
    }
}

/// Whether two branch instructions use one jump table. A branch by table ends its block, so only the last
/// instruction of each block is read.
pub(super) fn shares_a_jump_table(func: &Function) -> bool {
    let mut seen: BTreeSet<JumpTable> = BTreeSet::new();
    let instructions = func.layout.blocks().filter_map(|block| func.layout.last_inst(block));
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

/// Takes the slots that went out of the function and renumbers the rest.
fn drop_slots(func: &mut Function, gone: &BTreeMap<StackSlot, Laid>) {
    let mut renumbered: BTreeMap<StackSlot, StackSlot> = BTreeMap::new();
    let mut kept = PrimaryMap::new();
    for (slot, data) in func.sized_stack_slots.iter() {
        if !gone.contains_key(&slot) {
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
