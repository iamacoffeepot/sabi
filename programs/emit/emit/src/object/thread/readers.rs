//! Which instructions read each value, kept current while edges are rewritten.
//!
//! Cranelift keeps no such table, and a rewritten edge needs it twice: to know which values of the blocks it
//! leaves are read elsewhere, and to rewrite those reads. Reading the whole function for every edge made the pass
//! cost more than every other step together on a large function, so the table is made once, for a function that
//! has an edge to take, and each rewrite says what it changed.
//!
//! Only the values of blocks an edge can be taken through are asked about, so only those are watched: the table
//! holds every reader of a watched value and says nothing of any other. A value made after the table is watched
//! from the start, since each of its readers is told to the table as it is written.

use cranelift_codegen::entity::{EntityRef, SecondaryMap};
use cranelift_codegen::ir::{Block, Function, Inst, Value};
use std::collections::BTreeSet;

#[derive(Debug)]
pub(super) struct Readers {
    /// Each value with each instruction that reads it: every reader of a watched value, and of any other value
    /// only those written since the table was made.
    pairs: BTreeSet<(Value, Inst)>,
    /// The values the table holds every reader of.
    watched: SecondaryMap<Value, bool>,
}

impl Readers {
    /// The table of the function as it is, watching the parameters and results of `blocks`.
    pub(super) fn of(func: &Function, blocks: &[Block]) -> Self {
        let mut watched: SecondaryMap<Value, bool> = SecondaryMap::new();
        watched.resize(func.dfg.num_values());
        for &block in blocks {
            for &parameter in func.dfg.block_params(block) {
                watched[parameter] = true;
            }
            for inst in func.layout.block_insts(block) {
                for &result in func.dfg.inst_results(inst) {
                    watched[result] = true;
                }
            }
        }

        // Only a branch or a call reads anything but its plain arguments, and reading those alone is a walk of
        // a slice: the general reader of an instruction's values was most of what this table cost.
        let mut pairs: Vec<(Value, Inst)> = Vec::new();
        let mut note = |value: Value, inst: Inst| {
            let value = func.dfg.resolve_aliases(value);
            if watched[value] {
                pairs.push((value, inst));
            }
        };
        for block in func.layout.blocks() {
            for inst in func.layout.block_insts(block) {
                let opcode = func.dfg.insts[inst].opcode();
                let reads_more = opcode.is_branch() || opcode.is_terminator() || opcode.is_call();
                if reads_more {
                    func.dfg.inst_values(inst).for_each(|value| note(value, inst));
                } else {
                    func.dfg.inst_args(inst).iter().for_each(|&value| note(value, inst));
                }
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        Self { pairs: pairs.into_iter().collect(), watched }
    }

    /// Whether the table holds every reader of `value`.
    pub(super) fn watches(&self, value: Value) -> bool {
        self.watched[value]
    }

    /// Watches a value just made, which nothing reads yet.
    pub(super) fn watch(&mut self, value: Value) {
        self.watched[value] = true;
    }

    /// Notes every value `inst` reads now: for a new instruction, or after its operands were written.
    pub(super) fn reads(&mut self, func: &Function, inst: Inst) {
        self.pairs.extend(func.dfg.inst_values(inst).map(|value| (func.dfg.resolve_aliases(value), inst)));
    }

    /// Notes that `inst` reads `value`, which is no alias.
    pub(super) fn reads_value(&mut self, inst: Inst, value: Value) {
        self.pairs.insert((value, inst));
    }

    /// Notes that `inst` no longer reads `value`.
    pub(super) fn reads_no_more(&mut self, inst: Inst, value: Value) {
        self.pairs.remove(&(value, inst));
    }

    /// The instructions that read `value`, in the order of their numbers: all of them when the value is watched.
    pub(super) fn of_value(&self, value: Value) -> impl Iterator<Item = Inst> + '_ {
        let from_first = self.pairs.range((value, Inst::new(0))..);
        from_first.take_while(move |pair| pair.0 == value).map(|pair| pair.1)
    }
}
