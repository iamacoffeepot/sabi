//! Which calls of one caller are taken in, decided before any is.
//!
//! A call is a site when it is a plain `call` (not a patchable one) of a callee on offer, outside the caller's cold
//! blocks, not a call of the caller itself, with the signature the callee has, and, for a callee offered only to
//! loops, inside a natural loop of the caller. Sites inside a loop are taken first and the others after, each group
//! in layout order, while the caller's growth bounds allow: a loop's calls are the ones the bounds fold and the loop
//! passes need gone (the *Checks in loops* seam), so calls before the loop never crowd them out. The one call of a
//! single-call callee is taken whatever the bounds, and its size is not counted against them: the body moves.
//!
//! Sites are decided on the caller as it is before any call is taken in: taking one in splits its block, and the
//! instructions after it move to a new block that the caller's loop and cold sets do not name.

use super::shape::{cold_blocks, loop_blocks, unit_callee};
use super::super::switches::{Limit, Switches};
use super::{Callee, Tier};
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{self, Opcode};
use std::collections::BTreeMap;

/// The calls of `func`, the body of the function with module id `caller`, to take in, each with its callee's id.
/// `switches` are the unit's, for the limits on what one caller takes in.
pub(super) fn sites(
    bodies: &BTreeMap<u32, Callee>,
    caller: u32,
    func: &ir::Function,
    switches: Switches,
) -> BTreeMap<ir::Inst, u32> {
    if bodies.is_empty() {
        return BTreeMap::new();
    }
    let instructions =
        func.layout.blocks().flat_map(|block| func.layout.block_insts(block).map(move |inst| (block, inst)));
    let calls: Vec<(ir::Block, ir::Inst, u32)> = instructions
        .filter_map(|(block, inst)| site(bodies, caller, func, inst).map(|callee| (block, inst, callee)))
        .collect();
    if calls.is_empty() {
        return BTreeMap::new();
    }

    let cfg = ControlFlowGraph::with_function(func);
    let cold = cold_blocks(func, &cfg);
    let in_loop = loop_blocks(func, &cfg);

    let mut looped = Vec::new();
    let mut straight = Vec::new();
    for (block, inst, callee) in calls {
        let cold_block = cold.contains(&block) || func.layout.is_cold(block);
        if cold_block {
            continue;
        }
        let loop_block = in_loop.contains(&block);
        match (loop_block, bodies[&callee].tier) {
            (true, _) => looped.push((inst, callee)),
            (false, Tier::AnyHotSite | Tier::OnlyCall) => straight.push((inst, callee)),
            (false, Tier::LoopOnly) => {}
        }
    }

    let most_hot = switches.limit(Limit::InlineGrowthHot);
    let most_total = switches.limit(Limit::InlineGrowthTotal);
    let mut growth = Growth { hot: 0, total: 0, most_hot, most_total };
    let chosen = looped.into_iter().chain(straight).filter(|&(_, callee)| growth.takes(&bodies[&callee]));
    chosen.collect()
}

/// The callee's id when `inst` is a call the rules of the module allow to be taken in, wherever it stands.
fn site(bodies: &BTreeMap<u32, Callee>, caller: u32, func: &ir::Function, inst: ir::Inst) -> Option<u32> {
    let ir::InstructionData::Call { opcode: Opcode::Call, func_ref, .. } = func.dfg.insts[inst] else {
        return None;
    };
    let external = &func.dfg.ext_funcs[func_ref];
    if external.patchable {
        return None;
    }
    let callee = unit_callee(func, func_ref)?;
    let offered = bodies.get(&callee)?;
    let same_signature = func.dfg.signatures[external.signature] == offered.body.signature;
    let recursive = callee == caller;
    let allowed = same_signature && !recursive;
    allowed.then_some(callee)
}

/// What a caller has taken in so far.
struct Growth {
    hot: usize,
    total: usize,
    /// The unit's limits on the two.
    most_hot: usize,
    most_total: usize,
}

impl Growth {
    /// Whether the callee fits within the caller's growth bounds; if it does, it is counted. A single-call callee
    /// always fits and is not counted.
    fn takes(&mut self, callee: &Callee) -> bool {
        if callee.tier == Tier::OnlyCall {
            return true;
        }
        let hot = self.hot + callee.hot_size;
        let total = self.total + callee.total_size;
        let fits = hot <= self.most_hot && total <= self.most_total;
        if fits {
            self.hot = hot;
            self.total = total;
        }
        fits
    }
}
