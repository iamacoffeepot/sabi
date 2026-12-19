//! Where each variable needs a block parameter: at the iterated dominance frontier of its writes, where it is live
//! (pruned SSA).

use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{Block, Function};

/// A set of variables for each block.
#[derive(Clone)]
pub(super) struct Sets {
    words: usize,
    bits: Vec<u64>,
}

impl Sets {
    pub(super) fn new(blocks: usize, variables: usize) -> Self {
        let words = variables.div_ceil(64);
        Sets { words, bits: vec![0; blocks * words] }
    }

    pub(super) fn insert(&mut self, block: Block, variable: usize) {
        self.bits[index(block) * self.words + variable / 64] |= 1 << (variable % 64);
    }

    pub(super) fn contains(&self, block: Block, variable: usize) -> bool {
        self.bits[index(block) * self.words + variable / 64] & (1 << (variable % 64)) != 0
    }

    fn row(&self, block: Block) -> &[u64] {
        &self.bits[index(block) * self.words..(index(block) + 1) * self.words]
    }

    /// The variables in a block's set, in ascending order: only the set bits are visited, so a block costs its
    /// words and its members and not one test for every variable of the function.
    fn members(&self, block: Block) -> impl Iterator<Item = usize> + '_ {
        self.row(block).iter().enumerate().flat_map(|(position, &word)| {
            let mut left = word;
            std::iter::from_fn(move || {
                let bit = (left != 0).then(|| left.trailing_zeros() as usize)?;
                left &= left - 1;
                Some(position * 64 + bit)
            })
        })
    }
}

/// A block's position in a table that has one entry for every block of the function.
pub(super) fn index(block: Block) -> usize {
    block.as_u32() as usize
}

/// Live-in variables per reachable block: read before written there, or live out and not written; to a fixed point.
pub(super) fn liveness(domtree: &DominatorTree, cfg: &ControlFlowGraph, written: &Sets, exposed: &Sets) -> Sets {
    let mut live = exposed.clone();
    let mut out = vec![0u64; live.words];
    let mut changed = true;
    while changed {
        changed = false;
        for &block in domtree.cfg_postorder() {
            out.fill(0);
            for successor in cfg.succ_iter(block) {
                for (word, more) in out.iter_mut().zip(live.row(successor)) {
                    *word |= more;
                }
            }
            let start = index(block) * live.words;
            for (position, through) in out.iter().enumerate() {
                let before = live.bits[start + position];
                let after = before | (through & !written.bits[start + position]);
                changed |= after != before;
                live.bits[start + position] = after;
            }
        }
    }
    live
}

/// For each block, the variables it needs a parameter for, in ascending order.
pub(super) fn parameters(
    func: &Function,
    cfg: &ControlFlowGraph,
    domtree: &DominatorTree,
    variables: usize,
    written: &Sets,
    live: &Sets,
) -> Vec<Vec<usize>> {
    let blocks = func.dfg.num_blocks();
    let frontier = dominance_frontiers(blocks, cfg, domtree);
    let mut writers: Vec<Vec<Block>> = vec![Vec::new(); variables];
    for block in domtree.cfg_rpo().copied() {
        for variable in written.members(block) {
            writers[variable].push(block);
        }
    }

    let mut parameters: Vec<Vec<usize>> = vec![Vec::new(); blocks];
    // The last variable a block got a parameter for, one more than its number: zero is none yet.
    let mut placed = vec![0usize; blocks];
    for (variable, mut work) in writers.into_iter().enumerate() {
        while let Some(block) = work.pop() {
            for &join in &frontier[index(block)] {
                let wanted = live.contains(join, variable) && placed[index(join)] != variable + 1;
                if wanted {
                    placed[index(join)] = variable + 1;
                    parameters[index(join)].push(variable);
                    work.push(join);
                }
            }
        }
    }
    parameters
}

/// The dominance frontier of each reachable block.
fn dominance_frontiers(blocks: usize, cfg: &ControlFlowGraph, domtree: &DominatorTree) -> Vec<Vec<Block>> {
    let mut frontier: Vec<Vec<Block>> = vec![Vec::new(); blocks];
    for block in domtree.cfg_rpo().copied() {
        let predecessors: Vec<Block> =
            cfg.pred_iter(block).map(|predecessor| predecessor.block).filter(|p| domtree.is_reachable(*p)).collect();
        let Some(dominator) = domtree.idom(block) else {
            continue;
        };
        if predecessors.len() < 2 {
            continue;
        }
        for predecessor in predecessors {
            let mut runner = predecessor;
            while runner != dominator {
                // One join is handled at a time, so a runner reached twice has it last.
                let known = frontier[index(runner)].last() == Some(&block);
                if !known {
                    frontier[index(runner)].push(block);
                }
                let Some(up) = domtree.idom(runner) else {
                    break;
                };
                runner = up;
            }
        }
    }
    frontier
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches a member lost or made up where a block's set spans words, a member of another block's row, and
    /// members out of ascending order: the writers of a variable would then be other blocks, and a block
    /// parameter would go missing or land where nothing reads it.
    #[test]
    fn the_members_of_a_block_are_its_own_in_ascending_order_across_words() {
        let variables = 200;
        let mut sets = Sets::new(3, variables);
        let (first, second, third) = (Block::from_u32(0), Block::from_u32(1), Block::from_u32(2));
        for variable in [199, 0, 63, 64, 128, 65] {
            sets.insert(second, variable);
        }
        sets.insert(third, 7);

        assert_eq!(sets.members(first).collect::<Vec<_>>(), []);
        assert_eq!(sets.members(second).collect::<Vec<_>>(), [0, 63, 64, 65, 128, 199]);
        assert_eq!(sets.members(third).collect::<Vec<_>>(), [7]);
        let contained: Vec<usize> = (0..variables).filter(|&variable| sets.contains(second, variable)).collect();
        assert_eq!(sets.members(second).collect::<Vec<_>>(), contained);
    }
}
