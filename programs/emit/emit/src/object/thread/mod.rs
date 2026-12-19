//! Edge threading: an edge whose values already decide a branch further on goes straight to where that branch
//! would send it.
//!
//! A join block takes what differs by path as parameters, and the code after it often asks at once which path it
//! was: the `Option` a callee returned is matched by its caller, the size an arm just set to one is compared with
//! zero. The edge that passed a constant knows the answer. This pass follows each such edge through the blocks
//! ahead for as long as what it passes decides their branches (`path.rs`), and makes the edge go to the block the
//! last decided branch leads to. The blocks it no longer goes through still run for their other edges, so what
//! they did for this edge is copied onto it (`copy.rs`), up to a limit a unit sets, and every value they define
//! that is read further on becomes a block parameter where the edge and the old way meet (`repair.rs`).
//!
//! **What an edge decides** (`known.rs`): the unsigned range of each value, from constants, zero extensions,
//! masks, comparisons and `select`s. A `brif` is decided when its condition's range is zero alone or holds no
//! zero, a `br_table` when its index is one value.
//!
//! **What is never threaded.** An edge through a loop header: taking a header out of one way into its loop would
//! give the loop a second entry, and every loop of a function this program emits has one. With that rule no block
//! on the way dominates the edge's source, so nothing the edge carries is a value of an earlier turn. An edge
//! that leaves a `br_table` or a call with an exception edge. A function in which two branches share a jump
//! table: a destination of such a table is two edges at once.
//!
//! The loop headers are found once, before the first edge is rewritten (`shape.rs`): a rewrite adds no header,
//! so the set found first stays a superset and the rule holds for every later edge.

mod copy;
mod entries;
mod known;
mod path;
mod readers;
mod repair;
mod shape;
#[cfg(test)]
mod tests;

use super::promote;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{Block, Function, InstructionData, Value};
use entries::Entries;
use path::Edge;
use readers::Readers;
use repair::{Notes, Redefined};
use shape::Shape;

/// The numbers the pass decides by.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// The most instructions copied onto one edge.
    pub(super) copies: usize,
}

/// What the pass did to one function.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Threaded {
    /// Edges taken past at least one decided branch.
    pub(super) edges: usize,
    /// Instructions copied onto those edges.
    pub(super) copies: usize,
}

/// Takes every edge of the function past the branches it decides, and removes the blocks nothing enters any
/// more.
pub(super) fn thread(func: &mut Function, limits: Limits) -> Threaded {
    let mut threaded = Threaded::default();
    let candidates = candidates(func);
    if candidates.is_empty() || promote::shares_a_jump_table(func) {
        return threaded;
    }

    let mut shape = Shape::of(func);
    let decides = |&edge: &Edge| !path::walk(func, &shape.headers, edge, limits.copies).is_empty();
    let Some(first) = candidates.iter().position(decides) else {
        return threaded;
    };

    // Only a function with an edge to take pays for the tables of what enters each block and who reads each value.
    let mut entries = Entries::of(func);
    let mut readers = Readers::of(func, &within_reach(func, &shape, &candidates[first..], limits));
    let mut notes = Notes::default();
    for &edge in &candidates[first..] {
        let way = path::walk(func, &shape.headers, edge, limits.copies);
        if way.is_empty() {
            continue;
        }
        let Some(plan) = copy::plan(func, edge, &way) else {
            continue;
        };
        // Every block of a way is one the table watches ([`within_reach`]); were one not, its values' readers
        // would be unknown, and the edge is left as it is.
        let watched = plan.defined.keys().all(|&value| readers.watches(value));
        if !watched {
            continue;
        }

        let with_readers_elsewhere = plan.defined.keys().filter_map(|&value| {
            let home = copy::defining_block(func, value)?;
            let mut blocks = readers.of_value(value).map(|reader| func.layout.inst_block(reader));
            blocks.any(|block| block != Some(home)).then_some((value, home))
        });
        let read_elsewhere: Vec<(Value, Block)> = with_readers_elsewhere.collect();
        let copied = plan.copied(&|value| read_elsewhere.iter().any(|&(read, _)| read == value));
        let count = copied.iter().filter(|&&copy| copy).count();
        if count > limits.copies {
            continue;
        }

        let source = func.layout.inst_block(edge.branch);
        let (over, made) = plan.apply(func, &mut entries, &mut readers, edge, &copied);
        // A block made on the edge takes its source's place in the order.
        if let (Some(source), Some(fresh)) = (source, func.layout.inst_block(over.branch)) {
            shape.place[fresh] = shape.place[source];
        }
        for (value, block) in read_elsewhere {
            let on_edge = made.value(func, plan.defined[&value]);
            let redefined = Redefined { value, block, on_edge };
            repair::repair(func, &entries, &shape.place, &mut readers, &mut notes, over, redefined);
        }
        threaded.edges += 1;
        threaded.copies += made.count();
    }
    shape::remove_unreachable(func);
    threaded
}

/// The greatest number the value can be, read unsigned, as its own instruction and a few of its operands say:
/// what the pass knows of a value no edge decided. `None` for a value that is not an integer of at most 64 bits.
pub(super) fn greatest(func: &Function, value: Value) -> Option<u64> {
    known::of(func, &known::Decided::new(), value).map(|span| span.most)
}

/// The blocks an edge can be taken through: each block one of `edges` enters, and each block one of those leads
/// to, that is no loop header and holds no more instructions to copy than one edge may carry. A way starts at one
/// of the edges and goes on only through such blocks or through blocks made on an edge taken before it, and a
/// rewrite leads a block of the set only to a block made for it or to one a block of the set led to already, so
/// the set made before the first rewrite holds for every later one.
fn within_reach(func: &Function, shape: &Shape, edges: &[Edge], limits: Limits) -> Vec<Block> {
    let mut seen: SecondaryMap<Block, bool> = SecondaryMap::new();
    let mut pending: Vec<Block> = edges.iter().map(|edge| edge.call(func).block(&func.dfg.value_lists)).collect();
    let mut blocks = Vec::new();
    while let Some(block) = pending.pop() {
        if seen[block] {
            continue;
        }
        seen[block] = true;

        let to_copy = path::body(func, block).filter(|&inst| path::ordered(func, inst)).take(limits.copies + 1);
        let fits = !shape.headers[block] && to_copy.count() <= limits.copies;
        if !fits {
            continue;
        }
        blocks.push(block);
        if let Some(branch) = func.layout.last_inst(block) {
            pending.extend(entries::named(func, branch));
        }
    }
    blocks
}

/// The edges worth a walk, in layout order: those leaving a `jump` or a `brif` that pass a value of which
/// something is known. Most edges pass nothing or nothing known, and cost only this look.
fn candidates(func: &Function) -> Vec<Edge> {
    let nothing_decided = known::Decided::new();
    let mut edges = Vec::new();
    for block in func.layout.blocks() {
        let Some(branch) = func.layout.last_inst(block) else {
            continue;
        };
        let leaves_plainly =
            matches!(func.dfg.insts[branch], InstructionData::Jump { .. } | InstructionData::Brif { .. });
        if !leaves_plainly {
            continue;
        }
        let calls = func.dfg.insts[branch].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
        for (place, call) in calls.iter().enumerate() {
            let knows = |value: Value| {
                let span = known::of(func, &nothing_decided, value);
                span.is_some_and(|span| span.is_narrower_than(func.dfg.value_type(value)))
            };
            let mut values = call.args(&func.dfg.value_lists).filter_map(|argument| argument.as_value());
            if values.any(knows) {
                edges.push(Edge { branch, place });
            }
        }
    }
    edges
}
