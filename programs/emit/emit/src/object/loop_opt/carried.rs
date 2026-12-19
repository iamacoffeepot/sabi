//! Loads taken out of loops: what a turn reads is known from before the loop or from the turn before.
//!
//! A load in a loop is taken out in one of three ways, each a part that can be turned off alone:
//!
//! - **known before the loop**: the loop writes nothing that can reach the bytes, and the code that runs into the
//!   loop loaded or stored those same bytes with nothing written since. The load is that value. This is the load
//!   elimination of `load_cse.rs` carried over the one join it stops at, a loop's header, and it is what takes the
//!   load out of a rotated loop's test: the copy of the test before the loop has read the same bytes.
//! - **moved before the loop**: the loop writes nothing that can reach the bytes, and the load stands where the
//!   loop runs it on every entry before anything that could stop it, at the top of the header or of the blocks
//!   the header falls into without a branch. It moves to the block before the loop. This is `hoist.rs`'s rule for
//!   a load; that step leaves loads through a pointer off, because the header of a loop tested at its head runs
//!   once even when the body never does, and there the move saved little. After `rotate.rs` the header is the
//!   body's first block, and a load that moves from it ran once a turn.
//! - **carried from turn to turn**: the load stands at the top of the header as above, the loop does write the
//!   bytes, but at the end of every path back to the header the bytes' value is known: the last thing that
//!   touched them was a store of exactly those bytes, or a load of them. The header takes the value as a
//!   parameter, from one load before the loop on the way in and from each jump back as that path knows it. The
//!   stores stay: memory is as it was at every point. This is partial redundancy elimination of a load over a
//!   back edge, which Rattle's optimizer (Apache-2.0) calls carrying a load between turns; the name and the idea
//!   of looking for the turn before's store at the head are from its `motion/carried`. No code or constant is
//!   taken from it.
//!
//! Nothing here runs a load where the function would not have run one: a load only moves to the block before a
//! loop whose header was certain to run it first, with every instruction between certain to complete and no
//! store among them that can reach its bytes. What may write memory is judged as `hoist.rs` judges it
//! ([`Location::apart_from`]): a store is ruled out only at the same base with ranges that do not meet, or to
//! another frame slot, and a call is never ruled out.

use super::super::hoist::{self, Effects, Location};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::{EntityRef, SecondaryMap};
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{Block, Function, Inst, InstructionData, Opcode, Value};
use cranelift_codegen::loop_analysis::{Loop, LoopAnalysis};
use std::collections::BTreeMap;

/// What one run of the pass took out of loops.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(in crate::object) struct Carried {
    /// Loads replaced by a value known before the loop.
    pub(in crate::object) known: usize,
    /// Loads moved to the block before the loop.
    pub(in crate::object) moved: usize,
    /// Loads replaced by a parameter of the header.
    pub(in crate::object) carried: usize,
    /// Blocks made before a loop.
    pub(in crate::object) preheaders: usize,
}

impl Carried {
    pub(in crate::object) const fn any(self) -> bool {
        self.known > 0 || self.moved > 0 || self.carried > 0
    }

    /// Whether a block, a branch or a branch's arguments changed.
    pub(in crate::object) const fn restructured(self) -> bool {
        self.carried > 0 || self.preheaders > 0
    }
}

/// Which parts of the pass run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::object) struct Parts {
    pub(in crate::object) known: bool,
    pub(in crate::object) moved: bool,
    pub(in crate::object) carried: bool,
}

impl Parts {
    #[cfg(test)]
    pub(in crate::object) const ALL: Self = Self { known: true, moved: true, carried: true };
}

/// How many instructions before a loop are read for a value of the bytes a load in the loop reads.
const MOST_READ_BEFORE: usize = 96;

/// The most loads of one loop that are looked at: each is compared with each store of the loop.
const MOST_LOADS: usize = 32;

/// A load of the loop from an address the loop does not compute.
pub(super) struct Read {
    pub(super) inst: Inst,
    pub(super) location: Location,
}

/// Takes loads out of the loops of `func`.
pub(in crate::object) fn carry(func: &mut Function, parts: Parts) -> Carried {
    let mut stats = Carried::default();
    // Most bodies hold no loop, and are left here before any analysis of them is computed.
    if !hoist::branches_back(func) {
        return stats;
    }
    let mut cfg = ControlFlowGraph::with_function(func);
    let mut domtree = DominatorTree::with_function(func, &cfg);
    let mut nest = LoopAnalysis::new();
    nest.compute(func, &cfg, &domtree);
    if nest.loops().next().is_none() {
        return stats;
    }

    // The blocks of each loop, inner loops' blocks included, in reverse postorder.
    let mut members: SecondaryMap<Loop, Vec<Block>> = SecondaryMap::new();
    for &block in domtree.cfg_rpo() {
        let mut enclosing = nest.innermost_loop(block);
        while let Some(lp) = enclosing {
            members[lp].push(block);
            enclosing = nest.loop_parent(lp);
        }
    }
    let mut innermost_first: Vec<(usize, Loop)> = nest.loops().map(|lp| (hoist::depth(&nest, lp), lp)).collect();
    innermost_first.sort_by_key(|&(depth, lp)| (std::cmp::Reverse(depth), lp.index()));

    let mut inside: SecondaryMap<Block, bool> = SecondaryMap::new();
    for (_, lp) in innermost_first {
        let header = nest.loop_header(lp);
        let blocks = std::mem::take(&mut members[lp]);
        if func.layout.is_cold(header) {
            continue;
        }
        for &block in &blocks {
            inside[block] = true;
        }
        let effects = Effects::of(func, &blocks);

        if parts.known {
            stats.known += replace_known(func, &cfg, header, &blocks, &inside, &effects);
        }

        // The loads at the top are read only for the parts that take one from there.
        let top = match parts.moved || parts.carried {
            true => top_reads(func, &cfg, header, &inside),
            false => Vec::new(),
        };
        let mut moves: Vec<Inst> = Vec::new();
        let mut carries: Vec<(Inst, Vec<(Inst, Value)>)> = Vec::new();
        let (unwritten, written): (Vec<Read>, Vec<Read>) =
            top.into_iter().partition(|read| !effects.may_write(func, &read.location));
        if parts.moved {
            moves.extend(unwritten.iter().map(|read| read.inst));
        }
        if parts.carried && !written.is_empty() {
            let known = at_jumps_back(func, &cfg, header, &blocks, &inside, &written);
            for (read, by_jump) in written.iter().zip(known) {
                let Some(by_jump) = by_jump else {
                    continue;
                };
                let own = func.dfg.first_result(read.inst);
                let unchanged = by_jump.iter().all(|&(_, value)| value == own);
                match unchanged {
                    true if parts.moved => moves.push(read.inst),
                    true => {}
                    false => carries.push((read.inst, by_jump)),
                }
            }
        }

        if !(moves.is_empty() && carries.is_empty()) {
            let preheader = match hoist::existing_preheader(func, &cfg, header, &inside) {
                Some(block) => block,
                None => {
                    let made = hoist::make_preheader(func, &cfg, header, &inside);
                    stats.preheaders += 1;
                    cfg.compute(func);
                    domtree.compute(func, &cfg);
                    // The new block is part of every loop around this one, just before this loop's header.
                    let mut enclosing = nest.loop_parent(lp);
                    while let Some(outer) = enclosing {
                        let at = members[outer].iter().position(|&block| block == header);
                        if let Some(at) = at {
                            members[outer].insert(at, made);
                        }
                        enclosing = nest.loop_parent(outer);
                    }
                    made
                }
            };
            let jump = func.layout.last_inst(preheader).expect("the block before a loop ends in a jump");
            for inst in moves {
                func.layout.remove_inst(inst);
                func.layout.insert_inst(inst, jump);
                stats.moved += 1;
            }
            for (inst, by_jump) in carries {
                carry_one(func, header, jump, inst, &by_jump);
                stats.carried += 1;
            }
        }

        for &block in &blocks {
            inside[block] = false;
        }
    }
    stats
}

/// The loads at the top of the loop: in the header and the blocks it falls into without a branch, from an address
/// the loop does not compute, each with every instruction before it certain to complete and no store before it
/// that can reach its bytes. A load that may trap has no store before it at all, so that memory is as it was
/// when the trap fires.
pub(super) fn top_reads(
    func: &Function,
    cfg: &ControlFlowGraph,
    header: Block,
    inside: &SecondaryMap<Block, bool>,
) -> Vec<Read> {
    let nothing_leaves: SecondaryMap<Value, bool> = SecondaryMap::new();
    let mut reads = Vec::new();
    let mut stored: Vec<Location> = Vec::new();
    for block in hoist::header_chain(func, cfg, header, inside) {
        for inst in func.layout.block_insts(block) {
            let data = func.dfg.insts[inst];
            let opcode = data.opcode();
            match data {
                InstructionData::Load { flags, .. } => {
                    let traps = !func.dfg.mem_flags[flags].notrap();
                    let location = Location::read_by(func, inst);
                    let fixed = func
                        .dfg
                        .inst_values(inst)
                        .all(|value| hoist::defined_outside(func, inside, &nothing_leaves, value));
                    if let Some(location) = location {
                        let clear = stored.iter().all(|store| store.apart_from(&location, func));
                        let as_it_was = clear && (stored.is_empty() || !traps);
                        if fixed && as_it_was && reads.len() < MOST_LOADS {
                            reads.push(Read { inst, location });
                            continue;
                        }
                    }
                    if traps {
                        return reads;
                    }
                }
                InstructionData::Store { flags, .. } if func.dfg.mem_flags[flags].notrap() => {
                    match Location::written_by(func, inst) {
                        Some(location) => stored.push(location),
                        None => return reads,
                    }
                }
                InstructionData::Jump { opcode: Opcode::Jump, .. } => {}
                _ => {
                    let completes = !opcode.can_load()
                        && !opcode.can_store()
                        && !opcode.can_trap()
                        && !opcode.is_call()
                        && !opcode.is_branch()
                        && !opcode.is_return()
                        && !opcode.is_terminator()
                        && !opcode.other_side_effects();
                    if !completes {
                        return reads;
                    }
                }
            }
        }
    }
    reads
}

/// Whether the store `inst` leaves exactly the value the load `read` would then give: a plain store of the
/// load's type to the load's bytes, in the load's byte order.
fn gives(func: &Function, store: Inst, written: &Location, read: &Read) -> Option<Value> {
    let InstructionData::Store { opcode: Opcode::Store, args, flags, .. } = func.dfg.insts[store] else {
        return None;
    };
    let InstructionData::Load { opcode: Opcode::Load, flags: read_flags, .. } = func.dfg.insts[read.inst] else {
        return None;
    };
    let stored = func.dfg.resolve_aliases(args[0]);
    let same_type = func.dfg.value_type(stored) == func.dfg.value_type(func.dfg.first_result(read.inst));
    let same_order =
        func.dfg.mem_flags[flags].explicit_endianness() == func.dfg.mem_flags[read_flags].explicit_endianness();
    (same_type && same_order && written.same_bytes(&read.location)).then_some(stored)
}

/// Whether an instruction that is neither a load nor a store this pass follows may write memory.
fn writes_anything(opcode: Opcode) -> bool {
    opcode.can_store() || opcode.is_call() || opcode.other_side_effects()
}

/// Replaces each load of the loop whose bytes the loop leaves alone, and whose value the code that runs into the
/// loop already holds, by that value. Returns how many.
///
/// The code that runs into the loop is the one block that enters the header from outside, read from its end
/// backwards, and then the blocks before it for as long as each has one way in: every instruction read lies on
/// every path to the header, and nothing between it and the header is left unread.
fn replace_known(
    func: &mut Function,
    cfg: &ControlFlowGraph,
    header: Block,
    blocks: &[Block],
    inside: &SecondaryMap<Block, bool>,
    effects: &Effects,
) -> usize {
    let mut entries = cfg.pred_iter(header).filter(|entry| !inside[entry.block]);
    let (Some(entry), None) = (entries.next(), entries.next()) else {
        return 0;
    };

    let nothing_leaves: SecondaryMap<Value, bool> = SecondaryMap::new();
    let mut wanted: Vec<Read> = Vec::new();
    'blocks: for &block in blocks {
        for inst in func.layout.block_insts(block) {
            let Some(location) = Location::read_by(func, inst) else {
                continue;
            };
            let fixed =
                func.dfg.inst_values(inst).all(|value| hoist::defined_outside(func, inside, &nothing_leaves, value));
            if fixed && !effects.may_write(func, &location) {
                wanted.push(Read { inst, location });
                if wanted.len() == MOST_LOADS {
                    break 'blocks;
                }
            }
        }
    }
    if wanted.is_empty() {
        return 0;
    }

    let mut known: Vec<(Inst, Value)> = Vec::new();
    let mut block = entry.block;
    let mut cursor = func.layout.last_inst(block);
    for _ in 0..MOST_READ_BEFORE {
        let Some(inst) = cursor else {
            let mut ways_in = cfg.pred_iter(block);
            let (Some(only), None) = (ways_in.next(), ways_in.next()) else {
                break;
            };
            block = only.block;
            cursor = func.layout.last_inst(block);
            continue;
        };
        cursor = func.layout.prev_inst(inst);

        let opcode = func.dfg.insts[inst].opcode();
        if let Some(location) = Location::read_by(func, inst) {
            let result = func.dfg.first_result(inst);
            wanted.retain(|read| {
                let same = location.same_bytes(&read.location) && hoist::same_read(func, inst, read.inst);
                if same {
                    known.push((read.inst, result));
                }
                !same
            });
        } else if let Some(written) = Location::written_by(func, inst) {
            wanted.retain(|read| match gives(func, inst, &written, read) {
                Some(stored) => {
                    known.push((read.inst, stored));
                    false
                }
                None => written.apart_from(&read.location, func),
            });
        } else if writes_anything(opcode) {
            break;
        }
        if wanted.is_empty() {
            break;
        }
    }

    for &(inst, value) in &known {
        let result = func.dfg.first_result(inst);
        func.dfg.clear_results(inst);
        func.dfg.change_to_alias(result, value);
        func.layout.remove_inst(inst);
    }
    known.len()
}

/// For each read, the value its bytes hold at the end of each jump back to the header, when every such path
/// knows one: `None` for a read some path does not.
///
/// One walk of the loop's blocks in reverse postorder. A block begins with what all the blocks before it agree
/// on; the header, and a block entered from one not yet walked (the header of a loop inside this one), begin
/// knowing nothing. So a value known at a block's end was written or read on every path to there since the
/// header was last entered, and its definition dominates that end.
fn at_jumps_back(
    func: &Function,
    cfg: &ControlFlowGraph,
    header: Block,
    blocks: &[Block],
    inside: &SecondaryMap<Block, bool>,
    reads: &[Read],
) -> Vec<Option<Vec<(Inst, Value)>>> {
    let mut at_end: BTreeMap<Block, Vec<Option<Value>>> = BTreeMap::new();
    for &block in blocks {
        let mut held: Vec<Option<Value>> = vec![None; reads.len()];
        if block != header {
            let mut ways_in = cfg.pred_iter(block).map(|way| at_end.get(&way.block));
            if let Some(Some(first)) = ways_in.next() {
                held.clone_from(first);
                for way in ways_in {
                    for (at, value) in held.iter_mut().enumerate() {
                        let agrees = way.is_some_and(|other| other[at] == *value);
                        if !agrees {
                            *value = None;
                        }
                    }
                }
            }
        }

        for inst in func.layout.block_insts(block) {
            let opcode = func.dfg.insts[inst].opcode();
            if let Some(location) = Location::read_by(func, inst) {
                let result = func.dfg.first_result(inst);
                for (read, value) in reads.iter().zip(&mut held) {
                    let same = location.same_bytes(&read.location) && hoist::same_read(func, inst, read.inst);
                    if value.is_none() && same {
                        *value = Some(result);
                    }
                }
            } else if let Some(written) = Location::written_by(func, inst) {
                for (read, value) in reads.iter().zip(&mut held) {
                    match gives(func, inst, &written, read) {
                        Some(stored) => *value = Some(stored),
                        None if written.apart_from(&read.location, func) => {}
                        None => *value = None,
                    }
                }
            } else if writes_anything(opcode) {
                held.fill(None);
            }
        }
        at_end.insert(block, held);
    }

    let jumps_back: Vec<(Inst, Block)> =
        cfg.pred_iter(header).filter(|back| inside[back.block]).map(|back| (back.inst, back.block)).collect();
    let known_by_all = |at: usize| -> Option<Vec<(Inst, Value)>> {
        jumps_back.iter().map(|&(inst, block)| Some((inst, at_end.get(&block)?[at]?))).collect()
    };
    (0..reads.len()).map(known_by_all).collect()
}

/// Makes the load `inst` at the top of the loop a parameter of the header: a copy of the load before `jump`, the
/// jump into the loop, gives its first value, and each jump back gives what its path knows.
fn carry_one(func: &mut Function, header: Block, jump: Inst, inst: Inst, by_jump: &[(Inst, Value)]) {
    let result = func.dfg.first_result(inst);
    let ty = func.dfg.value_type(result);

    let first = func.dfg.clone_inst(inst);
    func.layout.insert_inst(first, jump);
    func.set_srcloc(first, func.srcloc(inst));
    let first_value = func.dfg.first_result(first);

    let parameter = func.dfg.append_block_param(header, ty);
    func.dfg.clear_results(inst);
    func.dfg.change_to_alias(result, parameter);
    func.layout.remove_inst(inst);

    let mut passes: Vec<(Inst, Value)> = vec![(jump, first_value)];
    passes.extend_from_slice(by_jump);
    for (branch, value) in passes {
        let value = func.dfg.resolve_aliases(value);
        let dfg = &mut func.dfg;
        let calls = dfg.insts[branch].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables);
        for call in calls {
            if call.block(&dfg.value_lists) == header {
                call.append_argument(value, &mut dfg.value_lists);
            }
        }
    }
}
