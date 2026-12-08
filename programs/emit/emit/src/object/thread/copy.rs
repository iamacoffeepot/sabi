//! What an edge taken past decided branches must carry, and the rewrite that makes it carry it.
//!
//! The blocks the edge used to go through still run for their other edges, so whatever they did for this edge is
//! done again on it: the instructions that touch memory, may trap or call are copied in their order, and of the
//! rest only those whose results something still reads. The copies stand in a block of their own on the edge;
//! when there is none to make, the edge names its new destination directly.

use super::entries::Entries;
use super::path::{self, Edge, Through};
use super::readers::Readers;
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::{Block, BlockArg, BlockCall, Function, Inst, InstBuilder, Value, ValueDef};
use std::collections::{BTreeMap, BTreeSet};

/// What a value of the blocks on the way is on the edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    /// A value defined outside those blocks, which the edge's source already has.
    Outside(Value),
    /// A result of the copy of one instruction of the way: the instruction's place in [`Plan::items`] and the
    /// result's place among its results.
    Copy { item: usize, result: usize },
}

/// One instruction of the way, as the edge would run it.
#[derive(Debug)]
struct Item {
    inst: Inst,
    /// What each value argument of the instruction is on the edge, in the instruction's order.
    operands: Vec<Origin>,
    /// Copied whether or not a result is read ([`path::ordered`]).
    ordered: bool,
}

/// The rewrite of one edge, decided and not yet made.
#[derive(Debug)]
pub(super) struct Plan {
    items: Vec<Item>,
    /// What every value the blocks on the way define is on the edge: their parameters and their results.
    pub(super) defined: BTreeMap<Value, Origin>,
    /// The block the edge goes to once the way is taken out, and what it is passed.
    target: Block,
    passes: Vec<Origin>,
}

/// The block that defines `value`.
pub(super) fn defining_block(func: &Function, value: Value) -> Option<Block> {
    match func.dfg.value_def(value) {
        ValueDef::Param(block, _) => Some(block),
        ValueDef::Result(inst, _) => func.layout.inst_block(inst),
        ValueDef::Union(..) => None,
    }
}

/// Plans taking `edge` straight to where `way` leaves its last block. `None` when an edge passes anything but
/// plain values, or when a block of the way reads a value that a block of the way defines later: the value of
/// an earlier turn of a loop, which the edge's copies cannot name.
pub(super) fn plan(func: &Function, edge: Edge, way: &[Through]) -> Option<Plan> {
    let on_the_way: BTreeSet<Block> = way.iter().map(|through| through.block).collect();
    let mut defined: BTreeMap<Value, Origin> = BTreeMap::new();
    let origin = |defined: &BTreeMap<Value, Origin>, value: Value| -> Option<Origin> {
        let value = func.dfg.resolve_aliases(value);
        if let Some(&origin) = defined.get(&value) {
            return Some(origin);
        }
        let later = defining_block(func, value).is_some_and(|block| on_the_way.contains(&block));
        (!later).then_some(Origin::Outside(value))
    };
    let origins = |defined: &BTreeMap<Value, Origin>, values: &[Value]| -> Option<Vec<Origin>> {
        values.iter().map(|&value| origin(defined, value)).collect()
    };

    let mut items: Vec<Item> = Vec::new();
    let mut arriving = edge;
    for through in way {
        let arguments = path::passed(func, arriving.call(func))?;
        let passes = origins(&defined, &arguments)?;
        defined.extend(func.dfg.block_params(through.block).iter().copied().zip(passes));

        for inst in path::body(func, through.block) {
            let operands = origins(&defined, func.dfg.inst_args(inst))?;
            let results = func.dfg.inst_results(inst).iter().enumerate();
            defined.extend(results.map(|(result, &value)| (value, Origin::Copy { item: items.len(), result })));
            items.push(Item { inst, operands, ordered: path::ordered(func, inst) });
        }
        arriving = through.leaves;
    }

    let last = arriving.call(func);
    let passes = origins(&defined, &path::passed(func, last)?)?;
    Some(Plan { items, defined, target: last.block(&func.dfg.value_lists), passes })
}

impl Plan {
    /// Which items are copied: the ordered ones, those a result of which the new destination is passed or
    /// `read_elsewhere` says is read outside its own block, and those a copied item reads.
    pub(super) fn copied(&self, read_elsewhere: &dyn Fn(Value) -> bool) -> Vec<bool> {
        let mut copied: Vec<bool> = self.items.iter().map(|item| item.ordered).collect();
        let read = self.defined.iter().filter(|(value, _)| read_elsewhere(**value)).map(|(_, origin)| origin);
        for origin in self.passes.iter().chain(read) {
            if let Origin::Copy { item, .. } = *origin {
                copied[item] = true;
            }
        }

        // An item reads only items before it, so one sweep from the last reaches every item a copy needs.
        for index in (0..self.items.len()).rev() {
            if !copied[index] {
                continue;
            }
            for operand in &self.items[index].operands {
                if let Origin::Copy { item, .. } = *operand {
                    copied[item] = true;
                }
            }
        }
        copied
    }

    /// Rewrites `edge` to go to the plan's destination, with the items `copied` marks in a new block on it.
    /// Returns the edge that now enters the destination and the value each origin became.
    pub(super) fn apply(
        &self,
        func: &mut Function,
        entries: &mut Entries,
        readers: &mut Readers,
        edge: Edge,
        copied: &[bool],
    ) -> (Edge, Made) {
        let source = func.layout.inst_block(edge.branch).expect("a branch that was walked from is in a block");
        let mut made = Made { copies: BTreeMap::new() };

        // A branch that already names the destination gets a block on this edge, so that its two edges into the
        // destination stay two.
        let destinations = func.dfg.insts[edge.branch]
            .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
            .iter()
            .map(|call| call.block(&func.dfg.value_lists));
        let named_already = destinations.enumerate().any(|(place, block)| place != edge.place && block == self.target);
        let any_copy = copied.iter().any(|&copy| copy);
        let entered_before = edge.call(func);
        let first = entered_before.block(&func.dfg.value_lists);
        let passed_before = path::passed(func, entered_before).expect("a walked edge passes plain values");
        if !(any_copy || named_already) {
            let passes = self.values(func, &made, &self.passes);
            redirect(func, readers, edge, self.target, &passes, &passed_before);
            entries.moved(func, edge.branch, first, self.target);
            return (edge, made);
        }

        let fresh = func.dfg.make_block();
        func.layout.insert_block_after(fresh, source);
        let cold = func.layout.is_cold(source) || func.layout.is_cold(self.target);
        if cold {
            func.layout.set_cold(fresh);
        }
        for (index, item) in self.items.iter().enumerate() {
            if !copied[index] {
                continue;
            }
            let copy = func.dfg.clone_inst(item.inst);
            let operands = self.values(func, &made, &item.operands);
            func.dfg.inst_args_mut(copy).copy_from_slice(&operands);
            func.layout.append_inst(copy, fresh);
            readers.reads(func, copy);
            for &result in func.dfg.inst_results(copy) {
                readers.watch(result);
            }
            made.copies.insert(index, copy);
        }
        let passes: Vec<BlockArg> = self.values(func, &made, &self.passes).into_iter().map(BlockArg::Value).collect();
        let jump = FuncCursor::new(func).at_bottom(fresh).ins().jump(self.target, &passes);
        readers.reads(func, jump);

        redirect(func, readers, edge, fresh, &[], &passed_before);
        entries.moved(func, edge.branch, first, fresh);
        entries.enters(self.target, jump);
        (Edge { branch: jump, place: 0 }, made)
    }

    fn values(&self, func: &Function, made: &Made, origins: &[Origin]) -> Vec<Value> {
        origins.iter().map(|&origin| made.value(func, origin)).collect()
    }
}

/// The copies an applied plan made, by item.
#[derive(Debug)]
pub(super) struct Made {
    copies: BTreeMap<usize, Inst>,
}

impl Made {
    /// The value an origin became. An origin whose item was not copied has none: nothing reads it.
    pub(super) fn value(&self, func: &Function, origin: Origin) -> Value {
        match origin {
            Origin::Outside(value) => value,
            Origin::Copy { item, result } => {
                let copy = self.copies.get(&item).expect("an item something reads was copied");
                func.dfg.inst_results(*copy)[result]
            }
        }
    }

    pub(super) fn count(&self) -> usize {
        self.copies.len()
    }
}

/// Makes `edge` enter `block`, passing `values` where it passed `before`.
fn redirect(func: &mut Function, readers: &mut Readers, edge: Edge, block: Block, values: &[Value], before: &[Value]) {
    let dfg = &mut func.dfg;
    let arguments = values.iter().map(|&value| BlockArg::Value(value));
    let call = BlockCall::new(block, arguments, &mut dfg.value_lists);
    dfg.insts[edge.branch].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)[edge.place] = call;

    // The branch may still read a value it no longer passes on this edge: all it reads is noted again.
    for &value in before {
        readers.reads_no_more(edge.branch, func.dfg.resolve_aliases(value));
    }
    readers.reads(func, edge.branch);
}
