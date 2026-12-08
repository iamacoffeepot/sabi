//! The branches that enter each block, kept current while edges are rewritten.
//!
//! The repair asks which edges enter a block, for every block a redefined value is live into. Cranelift's
//! control-flow graph answers from a tree of predecessors a block, and building one for every function the pass
//! rewrites cost as much as the pass's own walks; a list a block out of one pool answers the same question.

use super::path::Edge;
use cranelift_codegen::entity::{EntityList, ListPool, SecondaryMap};
use cranelift_codegen::ir::{Block, Function, Inst};

#[derive(Debug)]
pub(super) struct Entries {
    /// The branch instructions that name each block, each once.
    branches: SecondaryMap<Block, EntityList<Inst>>,
    pool: ListPool<Inst>,
}

/// The blocks `branch` names, in its order: one for each destination.
pub(super) fn named(func: &Function, branch: Inst) -> impl Iterator<Item = Block> + '_ {
    let calls = func.dfg.insts[branch].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
    calls.iter().map(|call| call.block(&func.dfg.value_lists))
}

impl Entries {
    /// The table of the function as it is.
    pub(super) fn of(func: &Function) -> Self {
        let mut entries = Self { branches: SecondaryMap::new(), pool: ListPool::new() };
        for block in func.layout.blocks() {
            let Some(branch) = func.layout.last_inst(block) else {
                continue;
            };
            for entered in named(func, branch) {
                // One branch's destinations are noted one after another, so a block it names twice has it last.
                let listed = entries.branches[entered].as_slice(&entries.pool).last() == Some(&branch);
                if !listed {
                    entries.branches[entered].push(branch, &mut entries.pool);
                }
            }
        }
        entries
    }

    /// Notes that `branch` names `block`.
    pub(super) fn enters(&mut self, block: Block, branch: Inst) {
        let listed = self.branches[block].as_slice(&self.pool).contains(&branch);
        if !listed {
            self.branches[block].push(branch, &mut self.pool);
        }
    }

    /// Notes that one destination of `branch` that named `old` names `new` now.
    pub(super) fn moved(&mut self, func: &Function, branch: Inst, old: Block, new: Block) {
        let still_names_old = named(func, branch).any(|block| block == old);
        let place = self.branches[old].as_slice(&self.pool).iter().position(|&listed| listed == branch);
        if let (false, Some(place)) = (still_names_old, place) {
            self.branches[old].swap_remove(place, &mut self.pool);
        }
        self.enters(new, branch);
    }

    /// The edges into `block`: each destination of a branch that names it, with the block the branch ends.
    pub(super) fn into<'a>(&'a self, func: &'a Function, block: Block) -> impl Iterator<Item = (Block, Edge)> + 'a {
        let branches = self.branches[block].as_slice(&self.pool).iter();
        let placed = branches.filter_map(|&branch| func.layout.inst_block(branch).map(|from| (from, branch)));
        placed.flat_map(move |(from, branch)| {
            let places = named(func, branch).enumerate().filter(move |&(_, entered)| entered == block);
            places.map(move |(place, _)| (from, Edge { branch, place }))
        })
    }
}
