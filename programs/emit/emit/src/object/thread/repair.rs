//! Makes every read of a value right again once an edge reaches the reader without passing the value's block.
//!
//! A value the way defined is, past the rewritten edge, either the block's own (on every old path) or what the
//! edge carries in its place. Where both can arrive, the block they meet at takes a parameter. The parameters are
//! placed by following the two definitions forward through the blocks the value is live into, and only there, so
//! none is made that nothing reads.
//!
//! One function is repaired many times, once for each value of each edge taken, so what a repair notes of a block
//! is kept in one table by block for all of them ([`Notes`]), each note marked with the repair that wrote it:
//! ordered maps made and dropped a repair were half of what the pass cost.

use super::entries::{self, Entries};
use super::path::Edge;
use super::readers::Readers;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{Block, Function, Inst, Value};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// One value a block of the way defines, with what the rewritten edge carries in its place.
#[derive(Debug, Clone, Copy)]
pub(super) struct Redefined {
    pub(super) value: Value,
    /// The block that defines `value`.
    pub(super) block: Block,
    pub(super) on_edge: Value,
}

/// Which definition of the value a block is entered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The value itself, from its own block.
    Own,
    /// What the rewritten edge carries.
    Edge,
    /// A parameter of this block, where more than one arrives.
    Joined(Block),
}

/// What one repair noted of a block.
#[derive(Debug, Clone, Copy, Default)]
struct Note {
    /// The repair that wrote the note, counted from one: a note of an earlier repair says nothing.
    repair: u32,
    /// What the block is entered with, once something has arrived.
    entered: Option<Reach>,
    /// Whether the block waits to be looked at again.
    waits: bool,
}

/// What the repairs of one function note of its blocks, and the lists a repair works through.
#[derive(Debug, Default)]
pub(super) struct Notes {
    of_block: SecondaryMap<Block, Note>,
    /// The number of the repair under way.
    repair: u32,
    /// The blocks the value is live into.
    live: Vec<Block>,
    pending: Vec<Block>,
    /// The blocks to look at again, the earliest in the order first.
    unsettled: BinaryHeap<Reverse<(u32, Block)>>,
}

impl Notes {
    /// What `block` is entered with in the repair under way, when it is live and something has arrived.
    fn entered(&self, block: Block) -> Option<Reach> {
        let note = self.of_block[block];
        let current = note.repair == self.repair;
        current.then_some(note.entered).flatten()
    }

    /// Puts `block` among those to look at, unless it is not live or waits already.
    fn wait(&mut self, place: &SecondaryMap<Block, u32>, block: Block) {
        let note = &mut self.of_block[block];
        let joins = note.repair == self.repair && !note.waits;
        if joins {
            note.waits = true;
            self.unsettled.push(Reverse((place[block], block)));
        }
    }
}

/// Rewrites every read of `redefined.value` outside its block to the definition that reaches the reader, adding
/// a block parameter wherever the value's own definition and `over`'s meet. `over` is the edge that carries
/// `redefined.on_edge`. `place` orders the blocks so that one comes after those that lead to it: the blocks are
/// settled in that order, which keeps a parameter from being made where a value only arrived late.
pub(super) fn repair(
    func: &mut Function,
    entries: &Entries,
    place: &SecondaryMap<Block, u32>,
    readers: &mut Readers,
    notes: &mut Notes,
    over: Edge,
    redefined: Redefined,
) {
    let placed = readers.of_value(redefined.value).map(|inst| (inst, func.layout.inst_block(inst)));
    let elsewhere =
        placed.filter_map(|(inst, block)| block.filter(|&block| block != redefined.block).map(|b| (inst, b)));
    let reading: Vec<(Inst, Block)> = elsewhere.collect();

    // The blocks the value is live into: from each reader back to the value's block or the rewritten edge.
    notes.of_block.resize(func.dfg.num_blocks());
    notes.repair += 1;
    notes.live.clear();
    notes.pending.clear();
    notes.pending.extend(reading.iter().map(|&(_, block)| block));
    while let Some(block) = notes.pending.pop() {
        if notes.of_block[block].repair == notes.repair {
            continue;
        }
        // Every live block waits to be looked at once.
        notes.of_block[block] = Note { repair: notes.repair, entered: None, waits: true };
        notes.unsettled.push(Reverse((place[block], block)));
        notes.live.push(block);
        let further = entries.into(func, block).filter(|&(from, edge)| edge != over && from != redefined.block);
        notes.pending.extend(further.map(|(from, _)| from));
    }

    // What arrives on one edge, as far as is settled.
    let arriving = |notes: &Notes, from: Block, edge: Edge| -> Option<Reach> {
        if edge == over {
            Some(Reach::Edge)
        } else if from == redefined.block {
            Some(Reach::Own)
        } else {
            notes.entered(from)
        }
    };
    // A block is looked at again whenever what one of its predecessors is entered with changes, the earliest in
    // the order first, so the work is the changes and not a sweep of every live block for each.
    while let Some(Reverse((_, block))) = notes.unsettled.pop() {
        notes.of_block[block].waits = false;
        let joined = Reach::Joined(block);
        if notes.of_block[block].entered == Some(joined) {
            continue;
        }
        let mut arrivals = entries.into(func, block).filter_map(|(from, edge)| arriving(notes, from, edge));
        let Some(first) = arrivals.next() else {
            continue;
        };
        let entered = if arrivals.all(|other| other == first) {
            first
        } else {
            joined
        };
        if notes.of_block[block].entered != Some(entered) {
            notes.of_block[block].entered = Some(entered);
            let branch = func.layout.last_inst(block).expect("a live block ends in a branch");
            for next in entries::named(func, branch) {
                notes.wait(place, next);
            }
        }
    }

    // The parameters are made in the order of the blocks' numbers.
    let ty = func.dfg.value_type(redefined.value);
    let mut joined: Vec<Block> =
        notes.live.iter().copied().filter(|&block| notes.entered(block) == Some(Reach::Joined(block))).collect();
    joined.sort_unstable();
    let mut parameters: Vec<(Block, Value)> = Vec::with_capacity(joined.len());
    for &block in &joined {
        let parameter = func.dfg.append_block_param(block, ty);
        readers.watch(parameter);
        parameters.push((block, parameter));
    }
    let value_of = |entered: Reach| match entered {
        Reach::Own => redefined.value,
        Reach::Edge => redefined.on_edge,
        Reach::Joined(block) => {
            let at = parameters
                .binary_search_by_key(&block, |&(joined, _)| joined)
                .expect("a joined block has its parameter");
            parameters[at].1
        }
    };

    for &(block, _) in &parameters {
        let into: Vec<(Block, Edge)> = entries.into(func, block).collect();
        for (from, edge) in into {
            // A predecessor nothing settled is one the entry never reaches: it passes the value as it stood.
            let passed = arriving(notes, from, edge).map_or(redefined.value, value_of);
            let dfg = &mut func.dfg;
            let calls = dfg.insts[edge.branch].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables);
            calls[edge.place].append_argument(passed, &mut dfg.value_lists);
            readers.reads_value(edge.branch, passed);
        }
    }
    for (inst, block) in reading {
        let Some(entered) = notes.entered(block) else {
            continue;
        };
        let read = value_of(entered);
        if read == redefined.value {
            continue;
        }
        let dfg = &mut func.dfg;
        let names_it = |value: &Value| dfg.resolve_aliases(*value) == redefined.value;
        let stale: Vec<Value> = dfg.inst_values(inst).filter(names_it).collect();
        dfg.map_inst_values(inst, |value| {
            if stale.contains(&value) {
                read
            } else {
                value
            }
        });
        readers.reads_no_more(inst, redefined.value);
        readers.reads_value(inst, read);
    }
}
