//! One walk of a function from its entry: which blocks are loop headers, which the entry reaches, and an order
//! in which a block comes after the blocks that lead to it.
//!
//! The pass needs the three for every function that has an edge worth a look, and a dominator tree for them cost
//! more than the pass itself. In a function whose loops each have one entry, the blocks a depth-first walk finds
//! still open when it meets them again are exactly the loop headers; in any other function they include them,
//! which is the side the pass's rule needs.

use super::entries;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{Block, Function};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Visit {
    #[default]
    Unseen,
    /// On the walk's way from the entry.
    Open,
    Done,
}

#[derive(Debug)]
pub(super) struct Shape {
    /// The blocks an edge enters from further along a way that started at them.
    pub(super) headers: SecondaryMap<Block, bool>,
    /// A block's place in reverse postorder, counted from one; zero for a block the entry does not reach. A
    /// block made later is given a place by whoever makes it.
    pub(super) place: SecondaryMap<Block, u32>,
}

impl Shape {
    pub(super) fn of(func: &Function) -> Self {
        let mut shape = Self { headers: SecondaryMap::new(), place: SecondaryMap::new() };
        let Some(entry) = func.layout.entry_block() else {
            return shape;
        };
        shape.headers.resize(func.dfg.num_blocks());
        shape.place.resize(func.dfg.num_blocks());

        let mut visits: SecondaryMap<Block, Visit> = SecondaryMap::new();
        visits.resize(func.dfg.num_blocks());
        let mut finished: Vec<Block> = Vec::new();
        let mut open: Vec<(Block, usize)> = vec![(entry, 0)];
        visits[entry] = Visit::Open;
        while let Some(&(block, taken)) = open.last() {
            let Some(next) = successor(func, block, taken) else {
                visits[block] = Visit::Done;
                finished.push(block);
                open.pop();
                continue;
            };
            if let Some(top) = open.last_mut() {
                top.1 += 1;
            }
            match visits[next] {
                Visit::Unseen => {
                    visits[next] = Visit::Open;
                    open.push((next, 0));
                }
                Visit::Open => shape.headers[next] = true,
                Visit::Done => {}
            }
        }

        for (after, &block) in finished.iter().rev().enumerate() {
            shape.place[block] = u32::try_from(after + 1).unwrap_or(u32::MAX);
        }
        shape
    }
}

/// The block the `place`th destination of the block's last instruction names.
fn successor(func: &Function, block: Block, place: usize) -> Option<Block> {
    let branch = func.layout.last_inst(block)?;
    let calls = func.dfg.insts[branch].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
    calls.get(place).map(|call| call.block(&func.dfg.value_lists))
}

/// Takes out of the layout every block the entry no longer reaches, with its instructions.
pub(super) fn remove_unreachable(func: &mut Function) {
    let mut reached: SecondaryMap<Block, bool> = SecondaryMap::new();
    reached.resize(func.dfg.num_blocks());
    let mut pending: Vec<Block> = func.layout.entry_block().into_iter().collect();
    while let Some(block) = pending.pop() {
        if reached[block] {
            continue;
        }
        reached[block] = true;
        if let Some(branch) = func.layout.last_inst(block) {
            pending.extend(entries::named(func, branch));
        }
    }

    let unreached: Vec<Block> = func.layout.blocks().filter(|&block| !reached[block]).collect();
    for block in unreached {
        while let Some(inst) = func.layout.last_inst(block) {
            func.layout.remove_inst(inst);
        }
        func.layout.remove_block(block);
    }
}
