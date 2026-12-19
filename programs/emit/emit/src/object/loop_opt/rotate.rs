//! Loop rotation: a loop tested at its head becomes a test before the loop and a loop tested at its foot.
//!
//! `while test { body }` is a header that tests and leaves, a body, and a jump back to the header. The body's
//! first block is then not the loop's: nothing in it is certain to run when the loop is entered, so a load it
//! repeats on every turn cannot be moved before the loop (`carried.rs`), and each turn takes the header's branch
//! and the jump back. Rotated, the loop is `if test { do { body } while test }`: the header's instructions are
//! copied to a block of their own on every way into the loop, which tests once and enters the body or leaves,
//! and the header itself stays behind as the test at the loop's foot, reached only by the jumps back. The body's
//! first block is the new header, and what stands at its top runs on every entry of the loop.
//!
//! Only instructions are copied, each onto a path that ran the header once before and runs one copy now, so the
//! rewrite is sound whatever the header holds: a load, a store, a trap and a call each still run as often and in
//! the same order. What limits it is size, and the values the header defines:
//!
//! - the header ends in a two-way branch with one side in the loop (the body) and one outside it (the exit), and
//!   holds at most [`Limits::header`] instructions before it;
//! - the body's first block is entered only from the header;
//! - a value the header defines is, once rotated, defined twice: by the header and by its copy. Each use of one
//!   outside the header must lie where one new block parameter stands for both: behind the body's first block,
//!   which takes it from the header and the copy as a parameter, or behind the exit when the exit is entered only
//!   from the header, likewise. A loop with a use anywhere else (past a `break` that meets the exit, say) is left.
//!
//! The header that stays behind is entered only by the jumps back. When that is one unconditional jump, the
//! header is joined to the block that jumps, and its parameters become that jump's arguments: a value the turn
//! changes is then passed once a turn, to the body's first block, as it was passed to the header before. The
//! copy is joined to the block that enters the loop in the same way.
//!
//! Loops are taken from one reading of the function's graph. A loop whose header, body or exit another rotation
//! of the same reading has rewritten is put off to the next reading, and so is a loop that has the shape only
//! once the loop inside it is rotated (its body began with that loop's header). A reading follows each one that
//! rotated a loop, and there are at most [`ROUNDS`].
//!
//! Rotation is what compilers have long called it (LLVM's `LoopRotate`); Rattle's optimizer (Apache-2.0) rotates
//! before it carries loads between turns for the same reason as here, which is where the order of the two steps
//! comes from. No code or constant is taken from either.

use super::super::hoist::{self, Effects};
use super::carried;
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{Block, BlockArg, Function, Inst, InstructionData, Opcode, Value, types};
use cranelift_codegen::loop_analysis::{Loop, LoopAnalysis};
use std::collections::BTreeMap;

/// What one run of the pass rewrote.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(in crate::object) struct Rotated {
    /// Loops rotated.
    pub(in crate::object) loops: usize,
}

/// The sizes the pass keeps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::object) struct Limits {
    /// The most instructions a header may hold before its branch for the loop to be rotated: each is copied.
    pub(in crate::object) header: usize,
}

/// Which loops the pass takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::object) enum Wanted {
    /// Every loop of the shape.
    Every,
    /// Only a loop whose body begins with a load `carried.rs` moves before the loop once the body's first block
    /// is the header: from an address the loop does not compute, of bytes the loop does not write. A rotation
    /// costs the copy of the header and saves nothing by itself in the lowered program, where a turn is one `if`
    /// and one `br` either way.
    ForLoads,
}

/// The most readings of the function's graph.
const ROUNDS: usize = 3;

/// Rotates the loops of `func` that are tested at their head.
pub(in crate::object) fn rotate(func: &mut Function, limits: Limits, wanted: Wanted) -> Rotated {
    let mut stats = Rotated::default();
    // Most bodies hold no loop, and are left here before any analysis of them is computed.
    if !hoist::branches_back(func) {
        return stats;
    }
    for _ in 0..ROUNDS {
        let round = round(func, limits, wanted);
        stats.loops += round.rotated;
        if round.rotated == 0 {
            break;
        }
    }
    stats
}

/// What one reading of the graph came to.
struct Round {
    rotated: usize,
}

/// A loop tested at its head.
struct Shape {
    header: Block,
    /// The header's branch.
    test: Inst,
    /// The side of the branch that stays in the loop, and its place among the branch's two.
    body: Block,
    body_arm: usize,
    /// The side that leaves, and whether the header is its one way in.
    exit: Block,
    exit_is_private: bool,
    /// The branches outside the loop that enter the header.
    entries: Vec<Inst>,
}

/// Where a use of a header's value lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Behind {
    Body,
    Exit,
}

fn round(func: &mut Function, limits: Limits, wanted: Wanted) -> Round {
    let cfg = ControlFlowGraph::with_function(func);
    let domtree = DominatorTree::with_function(func, &cfg);
    let mut nest = LoopAnalysis::new();
    nest.compute(func, &cfg, &domtree);

    let mut done = Round { rotated: 0 };
    let shapes: Vec<Shape> = nest.loops().filter_map(|lp| shape(func, &cfg, &nest, lp, limits, wanted)).collect();
    if shapes.is_empty() {
        return done;
    }

    // Which shape's header defines each value, counted from one: zero is none.
    let mut owner: SecondaryMap<Value, u32> = SecondaryMap::new();
    for (at, shape) in shapes.iter().enumerate() {
        for value in defined_in(func, shape.header) {
            owner[value] = at as u32 + 1;
        }
    }
    // Every use of a header's value outside that header.
    let mut uses: Vec<Vec<(Value, Inst)>> = vec![Vec::new(); shapes.len()];
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            for value in func.dfg.inst_values(inst) {
                let value = func.dfg.resolve_aliases(value);
                let Some(at) = (owner[value] as usize).checked_sub(1) else {
                    continue;
                };
                if shapes[at].header != block {
                    uses[at].push((value, inst));
                }
            }
        }
    }

    // A copy of a header stands where the header stood for every block but the header's own loop: whatever
    // dominated the header dominates the copy.
    let mut stands_for: BTreeMap<Block, Block> = BTreeMap::new();
    let mut tests: Vec<Block> = Vec::new();
    let mut rewritten: SecondaryMap<Block, bool> = SecondaryMap::new();
    for (at, shape) in shapes.iter().enumerate() {
        let touched = rewritten[shape.header] || rewritten[shape.body] || rewritten[shape.exit];
        if touched {
            continue;
        }
        let Some(places) = places(func, &domtree, &stands_for, shape, &uses[at]) else {
            continue;
        };

        let copy = copy_header(func, shape, &owner, at, &mut uses);
        stands_for.insert(copy, shape.header);
        carry(func, shape, copy, &places);
        tests.extend([copy, shape.header]);
        for block in [shape.header, shape.body, shape.exit] {
            rewritten[block] = true;
        }
        done.rotated += 1;
    }

    if !tests.is_empty() {
        let cfg = ControlFlowGraph::with_function(func);
        for block in tests {
            join_to_its_one_jump(func, &cfg, block);
        }
    }
    done
}

/// Joins `block` to the block that enters it, when it is entered only by one unconditional jump: its parameters
/// become the jump's arguments and its instructions take the jump's place. `cfg` is of the function before any
/// block was joined; a join moves instructions and leaves every other block's ways in as they were.
fn join_to_its_one_jump(func: &mut Function, cfg: &ControlFlowGraph, block: Block) {
    let mut ways_in = cfg.pred_iter(block);
    let (Some(only), None) = (ways_in.next(), ways_in.next()) else {
        return;
    };
    let jump = only.inst;
    let InstructionData::Jump { opcode: Opcode::Jump, destination } = func.dfg.insts[jump] else {
        return;
    };
    let Some(before) = func.layout.inst_block(jump) else {
        return;
    };
    if before == block || func.layout.is_cold(before) != func.layout.is_cold(block) {
        return;
    }

    let passed: Vec<Value> =
        destination.args(&func.dfg.value_lists).filter_map(|argument| argument.as_value()).collect();
    let parameters = func.dfg.block_params(block).to_vec();
    if passed.len() != parameters.len() {
        return;
    }
    func.dfg.detach_block_params(block);
    for (parameter, argument) in parameters.into_iter().zip(passed) {
        let argument = func.dfg.resolve_aliases(argument);
        func.dfg.change_to_alias(parameter, argument);
    }

    func.layout.remove_inst(jump);
    let insts: Vec<Inst> = func.layout.block_insts(block).collect();
    for inst in insts {
        func.layout.remove_inst(inst);
        func.layout.append_inst(inst, before);
    }
    func.layout.remove_block(block);
}

/// The values a block defines: its parameters and its instructions' results.
fn defined_in(func: &Function, block: Block) -> Vec<Value> {
    let mut values = func.dfg.block_params(block).to_vec();
    for inst in func.layout.block_insts(block) {
        values.extend_from_slice(func.dfg.inst_results(inst));
    }
    values
}

fn shape(
    func: &Function,
    cfg: &ControlFlowGraph,
    nest: &LoopAnalysis,
    lp: Loop,
    limits: Limits,
    wanted: Wanted,
) -> Option<Shape> {
    let header = nest.loop_header(lp);
    if func.layout.is_cold(header) {
        return None;
    }
    let test = func.layout.last_inst(header)?;
    let InstructionData::Brif { blocks, .. } = func.dfg.insts[test] else {
        return None;
    };
    let targets = blocks.map(|call| call.block(&func.dfg.value_lists));
    let stays = targets.map(|target| nest.is_in_loop(target, lp));
    let body_arm = match stays {
        [true, false] => 0,
        [false, true] => 1,
        _ => return None,
    };
    let (body, exit) = (targets[body_arm], targets[1 - body_arm]);
    let body_is_private = body != header && cfg.pred_iter(body).count() == 1;
    // The branch is not counted.
    let small = func.layout.block_insts(header).count() <= limits.header + 1;
    if !(body_is_private && small) {
        return None;
    }
    let worth_it = match wanted {
        Wanted::Every => true,
        Wanted::ForLoads => begins_with_a_load_that_leaves(func, cfg, nest, lp, body),
    };
    if !worth_it {
        return None;
    }

    let exit_is_private = cfg.pred_iter(exit).count() == 1;
    let outside = cfg.pred_iter(header).filter(|entry| !nest.is_in_loop(entry.block, lp));
    let mut entries: Vec<Inst> = outside.map(|entry| entry.inst).collect();
    entries.sort_unstable();
    entries.dedup();
    if entries.is_empty() {
        return None;
    }
    Some(Shape { header, test, body, body_arm, exit, exit_is_private, entries })
}

/// Whether the top of `body` holds a load that leaves the loop once `body` is its header: from an address the loop
/// does not compute, with nothing before it that could stop the turn, of bytes the loop does not write.
fn begins_with_a_load_that_leaves(
    func: &Function,
    cfg: &ControlFlowGraph,
    nest: &LoopAnalysis,
    lp: Loop,
    body: Block,
) -> bool {
    // Most bodies begin with no load at all, and are told apart before the loop's blocks are gathered.
    let loads = func.layout.block_insts(body).any(|inst| matches!(func.dfg.insts[inst], InstructionData::Load { .. }));
    let runs_on =
        func.layout.last_inst(body).is_some_and(|last| matches!(func.dfg.insts[last], InstructionData::Jump { .. }));
    if !(loads || runs_on) {
        return false;
    }

    let blocks: Vec<Block> = func.layout.blocks().filter(|&block| nest.is_in_loop(block, lp)).collect();
    let mut inside: SecondaryMap<Block, bool> = SecondaryMap::new();
    for &block in &blocks {
        inside[block] = true;
    }
    let reads = carried::top_reads(func, cfg, body, &inside);
    if reads.is_empty() {
        return false;
    }
    let effects = Effects::of(func, &blocks);
    reads.iter().any(|read| !effects.may_write(func, &read.location))
}

/// For each value of the header used outside it, where its uses lie. `None` when some use lies where neither
/// new parameter reaches: the loop is then left.
fn places(
    func: &Function,
    domtree: &DominatorTree,
    stands_for: &BTreeMap<Block, Block>,
    shape: &Shape,
    uses: &[(Value, Inst)],
) -> Option<Vec<(Value, Inst, Behind)>> {
    let mut places = Vec::with_capacity(uses.len());
    for &(value, inst) in uses {
        let block = func.layout.inst_block(inst)?;
        let block = stands_for.get(&block).copied().unwrap_or(block);
        let behind = if domtree.block_dominates(shape.body, block) {
            Behind::Body
        } else if shape.exit_is_private && domtree.block_dominates(shape.exit, block) {
            Behind::Exit
        } else {
            return None;
        };
        places.push((value, inst, behind));
    }
    Some(places)
}

/// Writes the copy of the header that the loop is entered through, and sends every entry to it. A value of
/// another loop's header that the copy uses is a new use of it, noted for that loop's rotation.
fn copy_header(
    func: &mut Function,
    shape: &Shape,
    owner: &SecondaryMap<Value, u32>,
    at: usize,
    uses: &mut [Vec<(Value, Inst)>],
) -> Block {
    let copy = func.dfg.make_block();
    func.layout.insert_block(copy, shape.header);

    let mut copies: BTreeMap<Value, Value> = BTreeMap::new();
    for parameter in func.dfg.block_params(shape.header).to_vec() {
        let ty = func.dfg.value_type(parameter);
        copies.insert(parameter, func.dfg.append_block_param(copy, ty));
    }

    let insts: Vec<Inst> = func.layout.block_insts(shape.header).collect();
    for inst in insts {
        let operands: Vec<Value> = func.dfg.inst_values(inst).map(|value| func.dfg.resolve_aliases(value)).collect();
        let copied: Vec<Value> = operands.iter().map(|value| copies.get(value).copied().unwrap_or(*value)).collect();
        let written = match func.dfg.insts[inst] {
            InstructionData::Brif { opcode, blocks, .. } if inst == shape.test => {
                // The operands are the condition and then each side's arguments, in order.
                let mut rest = copied.iter().copied();
                let arg = rest.next().expect("a branch has a condition");
                let blocks = blocks.map(|call| {
                    let target = call.block(&func.dfg.value_lists);
                    let count = call.args(&func.dfg.value_lists).count();
                    let passed: Vec<BlockArg> = rest.by_ref().take(count).map(BlockArg::Value).collect();
                    func.dfg.block_call(target, &passed)
                });
                let branch = func.dfg.make_inst(InstructionData::Brif { opcode, arg, blocks });
                func.dfg.make_inst_results(branch, types::INVALID);
                branch
            }
            _ => {
                let twin = func.dfg.clone_inst(inst);
                func.dfg.overwrite_inst_values(twin, copied.iter().copied());
                let results = func.dfg.inst_results(inst).to_vec();
                let twins = func.dfg.inst_results(twin).to_vec();
                copies.extend(results.into_iter().zip(twins));
                twin
            }
        };
        func.layout.append_inst(written, copy);
        func.set_srcloc(written, func.srcloc(inst));

        for value in operands {
            let other = (owner[value] as usize).checked_sub(1).filter(|&other| other != at);
            if let Some(other) = other {
                uses[other].push((value, written));
            }
        }
    }

    for &entry in &shape.entries {
        let dfg = &mut func.dfg;
        let calls = dfg.insts[entry].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables);
        for call in calls {
            if call.block(&dfg.value_lists) == shape.header {
                call.set_block(copy, &mut dfg.value_lists);
            }
        }
    }
    copy
}

/// Passes one more argument along one side of a branch.
fn pass(func: &mut Function, branch: Inst, arm: usize, value: Value) {
    let dfg = &mut func.dfg;
    let calls = dfg.insts[branch].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables);
    calls[arm].append_argument(value, &mut dfg.value_lists);
}

/// Gives each value of the header that is used outside it a parameter of the block its uses lie behind, passed
/// by the header and by the copy, and makes those uses read the parameter.
fn carry(func: &mut Function, shape: &Shape, copy: Block, places: &[(Value, Inst, Behind)]) {
    let copy_test = func.layout.last_inst(copy).expect("the copy ends in the header's branch");
    // The copy's values, in the order of the header's: the two blocks hold the same instructions.
    let originals = defined_in(func, shape.header);
    let twins = defined_in(func, copy);
    let twin_of: BTreeMap<Value, Value> = originals.into_iter().zip(twins).collect();

    let mut parameters: BTreeMap<(Value, Behind), Value> = BTreeMap::new();
    for &(value, inst, behind) in places {
        let parameter = match parameters.get(&(value, behind)) {
            Some(&parameter) => parameter,
            None => {
                let (block, arm) = match behind {
                    Behind::Body => (shape.body, shape.body_arm),
                    Behind::Exit => (shape.exit, 1 - shape.body_arm),
                };
                let ty = func.dfg.value_type(value);
                let parameter = func.dfg.append_block_param(block, ty);
                pass(func, shape.test, arm, value);
                pass(func, copy_test, arm, twin_of[&value]);
                parameters.insert((value, behind), parameter);
                parameter
            }
        };
        let operands: Vec<Value> = func.dfg.inst_values(inst).collect();
        let read: Vec<Value> = operands
            .into_iter()
            .map(|operand| match func.dfg.resolve_aliases(operand) == value {
                true => parameter,
                false => operand,
            })
            .collect();
        func.dfg.overwrite_inst_values(inst, read.into_iter());
    }
}
