//! Unsigned range folding, comparisons a dominating branch implies, and trivial branch simplification on Cranelift
//! IR.
//!
//! Cranelift's egraph mid-end does not track unsigned value ranges across `uextend`, `uload8`/`uload16`, `band`,
//! `ushr`, or acyclic merge parameters, and it does not use the outcome of a branch in the blocks the branch
//! dominates. As a result, common Rust idioms keep redundant checks and switches in the emitted WASM:
//! - indexing a 256-entry lookup table by a `u8` (`uextend.i32(i8) <u 256` or `(x & 255) <u 256`) emits a
//!   `panic_bounds_check` branch on every byte;
//! - matching on a 2-variant `Option`/`Result`/`bool` whose discriminant is proven in `{0, 1}` emits a `br_table`
//!   with an unreachable default trap block instead of a plain `brif`;
//! - `while i < len { xs[i] }` tests `i < len` for the loop and again for the index.
//!
//! This pass walks the dominator tree, computing sound `[umin, umax]` unsigned bounds (`range.rs`) and, in the
//! blocks a branch edge dominates, what the branch's outcome says about its condition and the values it compared
//! (`implied.rs`). It folds statically determined `icmp` instructions to constants, turns decided `brif`/`br_table`
//! into unconditional `jump`, removes conditional traps that cannot fire, and lowers `br_table` whose index is
//! proven in `{0, 1}` into `brif`.
//!
//! Blocks are visited parents first and, among the children of one block, in reverse postorder. Every definition is
//! therefore seen before its uses, and every block that reaches a join by a forward edge is finished before the
//! join is entered.

mod implied;
mod known;
mod range;

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{Block, BlockArg, BlockCall, Function, Inst, InstBuilder, InstructionData, Opcode};
use known::{Known, Range, int_mask};

/// What one run of the pass simplified.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Folded {
    /// Comparisons replaced by constant `0` or `1`.
    pub(super) comparisons: usize,
    /// Conditional branches or jump tables turned into simpler control flow (`jump` or `brif`).
    pub(super) branches: usize,
    /// Conditional traps removed because their condition cannot make them fire.
    pub(super) traps: usize,
}

impl Folded {
    pub(super) const fn any(self) -> bool {
        self.comparisons > 0 || self.branches > 0 || self.traps > 0
    }
}

/// Which parts of the pass run. Each can be turned off alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Parts {
    /// Use the outcome of a branch or a conditional trap in the code it dominates.
    pub(super) implied: bool,
}

#[cfg(test)]
impl Parts {
    pub(super) const ALL: Self = Self { implied: true };
}

/// Folds statically known integer comparisons and simplifies decided branches, with every part on.
#[cfg(test)]
pub(super) fn fold(func: &mut Function) -> Folded {
    fold_parts(func, Parts::ALL)
}

/// One step of the walk over the dominator tree.
enum Step {
    Enter(Block),
    /// Leave a block's subtree: forget what was learned since the mark.
    Leave(usize),
}

/// The ranges of the arguments that reach blocks' parameters along the forward edges finished so far: per
/// parameter, the smallest range that holds every argument. One vector for the whole body, a block's parameters
/// side by side in it from the first edge that arrives.
#[derive(Default)]
struct Arriving {
    ranges: Vec<Range>,
    /// Where a block's ranges start in `ranges` and how many there are; none until the first edge arrives.
    places: SecondaryMap<Block, (u32, u32)>,
}

impl Arriving {
    fn of(&self, block: Block) -> &[Range] {
        let (start, count) = self.places[block];
        &self.ranges[start as usize..(start + count) as usize]
    }

    /// The ranges of `block`'s `count` parameters, made the range no value is in when no edge has arrived yet.
    fn of_mut(&mut self, block: Block, count: usize) -> &mut [Range] {
        if self.places[block].1 == 0 {
            self.places[block] = (self.ranges.len() as u32, count as u32);
            self.ranges.resize(self.ranges.len() + count, NONE);
        }
        let (start, count) = self.places[block];
        &mut self.ranges[start as usize..(start + count) as usize]
    }
}

/// The range no value is in, which the first arriving argument replaces.
const NONE: Range = (u64::MAX, 0);

/// Whether the body holds an instruction the fold can rewrite: a comparison, a conditional branch, a jump table
/// or a conditional trap. A body with none is as the fold would leave it, and costs one look at each instruction.
pub(super) fn holds_a_test(func: &Function) -> bool {
    let mut opcodes =
        func.layout.blocks().flat_map(|block| func.layout.block_insts(block)).map(|inst| func.dfg.insts[inst].opcode());
    opcodes
        .any(|opcode| matches!(opcode, Opcode::Icmp | Opcode::Brif | Opcode::BrTable | Opcode::Trapz | Opcode::Trapnz))
}

/// Folds statically known integer comparisons and simplifies decided branches, with a graph and a dominator tree
/// of its own.
pub(super) fn fold_parts(func: &mut Function, parts: Parts) -> Folded {
    if !holds_a_test(func) {
        return Folded::default();
    }
    let cfg = ControlFlowGraph::with_function(func);
    let domtree = DominatorTree::with_function(func, &cfg);
    fold_flow(func, &cfg, &domtree, parts)
}

/// Folds statically known integer comparisons and simplifies decided branches. `cfg` and `domtree` are the body's
/// as it is given; a branch the fold decides leaves them stale.
pub(super) fn fold_flow(func: &mut Function, cfg: &ControlFlowGraph, domtree: &DominatorTree, parts: Parts) -> Folded {
    let mut stats = Folded::default();
    let Some(entry) = func.layout.entry_block() else {
        return stats;
    };

    // A block's position in reverse postorder, from 1; 0 for a block that cannot be reached.
    let mut position: SecondaryMap<Block, u32> = SecondaryMap::new();
    for (index, &block) in domtree.cfg_rpo().enumerate() {
        position[block] = index as u32 + 1;
    }

    let mut known = Known::new();
    let mut arriving = Arriving::default();
    let mut finished: SecondaryMap<Block, bool> = SecondaryMap::new();
    let mut steps = vec![Step::Enter(entry)];
    while let Some(step) = steps.pop() {
        let block = match step {
            Step::Leave(mark) => {
                known.rollback(mark);
                continue;
            }
            Step::Enter(block) => block,
        };
        steps.push(Step::Leave(known.mark()));
        // The children are entered in the order the tree gives them: the last pushed is the first taken.
        let first_child = steps.len();
        steps.extend(domtree.children(block).map(Step::Enter));
        steps[first_child..].reverse();

        join_parameter_ranges(func, cfg, &position, &finished, &arriving, block, &mut known);
        if parts.implied {
            assume_dominating_edge(func, cfg, block, &mut known);
        }
        // An instruction the fold writes goes in before the one it is at, so the next one is read first.
        let mut next = func.layout.first_inst(block);
        while let Some(inst) = next {
            next = func.layout.next_inst(inst);
            fold_inst(func, inst, parts, &mut known, &mut stats);
        }
        record_arriving(func, &position, block, &known, &mut arriving);
        finished[block] = true;
    }

    stats
}

fn fold_inst(func: &mut Function, inst: Inst, parts: Parts, known: &mut Known, stats: &mut Folded) {
    match func.dfg.insts[inst] {
        InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args } => {
            let result = func.dfg.first_result(inst);
            let lhs = func.dfg.resolve_aliases(args[0]);
            let rhs = func.dfg.resolve_aliases(args[1]);
            let operand_type = func.dfg.value_type(lhs);
            let by_range = range::eval_icmp(cond, operand_type, known.range(func, lhs), known.range(func, rhs));
            // Relations are kept for scalar integers only; a vector comparison has a vector result.
            let scalar = int_mask(operand_type).is_some();
            let by_relation = match (by_range, parts.implied && scalar) {
                (None, true) => known.relation(lhs, rhs).decides(cond),
                _ => None,
            };
            match by_range.or(by_relation) {
                Some(folded) => {
                    let res_ty = func.dfg.value_type(result);
                    let bit = u64::from(folded);
                    let new_val = FuncCursor::new(func).at_inst(inst).ins().iconst(res_ty, i64::from(folded));
                    func.dfg.clear_results(inst);
                    func.dfg.change_to_alias(result, new_val);
                    func.layout.remove_inst(inst);
                    known.set_range(new_val, (bit, bit));
                    stats.comparisons += 1;
                }
                None => known.set_range(result, (0, 1)),
            }
        }
        InstructionData::Brif { opcode: Opcode::Brif, arg, blocks } => {
            let Some((lowest, highest)) = known.range(func, arg) else {
                return;
            };
            let taken = match (lowest > 0, highest == 0) {
                (true, _) => blocks[0],
                (_, true) => blocks[1],
                _ => return,
            };
            let (dest, dest_args) = block_call_parts(func, taken);
            FuncCursor::new(func).at_inst(inst).ins().jump(dest, &dest_args);
            func.layout.remove_inst(inst);
            stats.branches += 1;
        }
        InstructionData::BranchTable { opcode: Opcode::BrTable, arg, table } => {
            let index = func.dfg.resolve_aliases(arg);
            let Some((lo, hi)) = known.range(func, index) else {
                return;
            };
            let slice_len = func.dfg.jump_tables[table].as_slice().len();
            if lo == hi {
                let target = usize::try_from(lo)
                    .ok()
                    .and_then(|idx| func.dfg.jump_tables[table].as_slice().get(idx).copied())
                    .unwrap_or_else(|| func.dfg.jump_tables[table].default_block());
                let (dest, dest_args) = block_call_parts(func, target);
                FuncCursor::new(func).at_inst(inst).ins().jump(dest, &dest_args);
                func.layout.remove_inst(inst);
                stats.branches += 1;
            } else if hi <= 1 && slice_len >= 2 {
                let b0 = func.dfg.jump_tables[table].as_slice()[0];
                let b1 = func.dfg.jump_tables[table].as_slice()[1];
                let (b0_block, b0_args) = block_call_parts(func, b0);
                let (b1_block, b1_args) = block_call_parts(func, b1);
                FuncCursor::new(func).at_inst(inst).ins().brif(index, b1_block, &b1_args, b0_block, &b0_args);
                func.layout.remove_inst(inst);
                stats.branches += 1;
            }
        }
        InstructionData::CondTrap { opcode, arg, .. } if parts.implied => {
            // `trapz` passes when its condition is non-zero, `trapnz` when it is zero.
            let passes_when_non_zero = opcode == Opcode::Trapz;
            let Some((lowest, highest)) = known.range(func, arg) else {
                return;
            };
            let never_fires = if passes_when_non_zero {
                lowest > 0
            } else {
                highest == 0
            };
            if never_fires {
                func.layout.remove_inst(inst);
                stats.traps += 1;
            } else {
                // Whatever runs after the trap runs only when it passed.
                implied::assume(func, known, arg, passes_when_non_zero);
            }
        }
        InstructionData::Binary { opcode: Opcode::Urem, args } if parts.implied => {
            record_range(func, inst, known);
            // What runs after the remainder runs only when the divisor was not zero: the result is below it.
            implied::assume_remainder(known, func.dfg.first_result(inst), func.dfg.resolve_aliases(args[1]));
        }
        _ => record_range(func, inst, known),
    }
}

fn record_range(func: &Function, inst: Inst, known: &mut Known) {
    if let Some((result, range)) = range::infer_inst_range(func, inst, known) {
        known.set_range(result, range);
    }
}

fn block_call_parts(func: &Function, call: BlockCall) -> (Block, Vec<BlockArg>) {
    let block = call.block(&func.dfg.value_lists);
    let args = call.args(&func.dfg.value_lists).collect();
    (block, args)
}

/// When `block` has one way in and that is one arm of a `brif`, records what taking that arm says about the
/// condition. The other arm must lead elsewhere: a `brif` with both arms on `block` says nothing.
fn assume_dominating_edge(func: &Function, cfg: &ControlFlowGraph, block: Block, known: &mut Known) {
    let mut predecessors = cfg.pred_iter(block);
    let (Some(only), None) = (predecessors.next(), predecessors.next()) else {
        return;
    };
    // The predecessor's terminator as it is now: a branch this pass already decided is a `jump` and says nothing.
    let Some(terminator) = func.layout.last_inst(only.block) else {
        return;
    };
    let InstructionData::Brif { opcode: Opcode::Brif, arg, blocks } = func.dfg.insts[terminator] else {
        return;
    };
    let on_true = blocks[0].block(&func.dfg.value_lists) == block;
    let on_false = blocks[1].block(&func.dfg.value_lists) == block;
    match (on_true, on_false) {
        (true, false) => implied::assume(func, known, arg, true),
        (false, true) => implied::assume(func, known, arg, false),
        _ => {}
    }
}

/// Gives the parameters of an acyclic join the ranges of the arguments that arrived. A block reached by a back
/// edge (a loop header) gets none: its arguments from the loop are not known yet.
fn join_parameter_ranges(
    func: &Function,
    cfg: &ControlFlowGraph,
    position: &SecondaryMap<Block, u32>,
    finished: &SecondaryMap<Block, bool>,
    arriving: &Arriving,
    block: Block,
    known: &mut Known,
) {
    let params = func.dfg.block_params(block);
    let ranges = arriving.of(block);
    if params.is_empty() || ranges.len() != params.len() {
        return;
    }
    for predecessor in cfg.pred_iter(block) {
        let reachable = position[predecessor.block] != 0;
        let forward = position[predecessor.block] < position[block];
        let seen = finished[predecessor.block];
        if reachable && !(forward && seen) {
            return;
        }
    }

    for (&param, &(lowest, highest)) in params.iter().zip(ranges) {
        let arrived = lowest <= highest;
        if arrived && let Some(mask) = int_mask(func.dfg.value_type(param)) {
            known.set_range(param, (lowest.min(mask), highest.min(mask)));
        }
    }
}

/// Adds the ranges of the arguments `block` passes along each of its forward edges to what arrives at the edge's
/// target, as they are known at the end of `block`.
fn record_arriving(
    func: &Function,
    position: &SecondaryMap<Block, u32>,
    block: Block,
    known: &Known,
    arriving: &mut Arriving,
) {
    let Some(terminator) = func.layout.last_inst(block) else {
        return;
    };
    let calls = func.dfg.insts[terminator].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
    for call in calls {
        let target = call.block(&func.dfg.value_lists);
        let forward = position[block] < position[target];
        if !forward || call.len(&func.dfg.value_lists) == 0 {
            continue;
        }
        let ranges = arriving.of_mut(target, call.len(&func.dfg.value_lists));
        for (range, arg) in ranges.iter_mut().zip(call.args(&func.dfg.value_lists)) {
            // An argument that is not a value (the result of a call on an exception edge) may be anything.
            let (lowest, highest) = arg.as_value().and_then(|value| known.range(func, value)).unwrap_or((0, u64::MAX));
            *range = (range.0.min(lowest), range.1.max(highest));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Function {
        cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
    }

    fn verify(func: &Function) {
        let flags = cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder());
        cranelift_codegen::verify_function(func, &flags).unwrap();
    }

    #[test]
    fn u8_table_bounds_check_folds_and_kills_panic_branch() {
        let mut func = parse(
            "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                v1 = uload8.i32 v0
                v2 = iconst.i32 256
                v3 = icmp ult v1, v2
                brif v3, block1, block2
            block1:
                return v1
            block2:
                trap user1
            }",
        );
        let folded = fold(&mut func);
        assert_eq!(folded, Folded { comparisons: 1, branches: 1, traps: 0 });
        verify(&func);
    }

    #[test]
    fn masked_bounds_check_folds() {
        let mut func = parse(
            "function u0:0(i32) -> i8 system_v {
            block0(v0: i32):
                v1 = iconst.i32 255
                v2 = band v0, v1
                v3 = iconst.i32 256
                v4 = icmp ult v2, v3
                return v4
            }",
        );
        let folded = fold(&mut func);
        assert_eq!(folded.comparisons, 1);
        verify(&func);
    }

    #[test]
    fn binary_discriminant_br_table_lowers_to_brif() {
        let mut func = parse(
            "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                brif v0, block1, block2
            block1:
                v1 = iconst.i32 0
                jump block3(v1)
            block2:
                v2 = iconst.i32 1
                jump block3(v2)
            block3(v3: i32):
                br_table v3, block6, [block4, block5]
            block4:
                v4 = iconst.i32 10
                return v4
            block5:
                v5 = iconst.i32 20
                return v5
            block6:
                trap user1
            }",
        );
        let folded = fold(&mut func);
        assert_eq!(folded.branches, 1);
        verify(&func);
    }

    #[test]
    fn unbounded_br_table_is_kept() {
        let mut func = parse(
            "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                br_table v0, block3, [block1, block2]
            block1:
                v1 = iconst.i32 10
                return v1
            block2:
                v2 = iconst.i32 20
                return v2
            block3:
                trap user1
            }",
        );
        let folded = fold(&mut func);
        assert_eq!(folded, Folded::default());
        verify(&func);
    }

    /// The text of `func` after the pass, for tests that state what comes out.
    fn text(func: &Function) -> String {
        func.display().to_string()
    }

    const GUARDED_INDEX: &str = "function u0:0(i32, i32) -> i32 system_v {
        block0(v0: i32, v1: i32):
            v2 = iconst.i32 0
            jump block1(v2)
        block1(v3: i32):
            v4 = icmp ult v3, v1
            brif v4, block2, block5
        block2:
            v5 = icmp ult v3, v1
            brif v5, block3, block4
        block3:
            v10 = iconst.i32 2
            v6 = ishl v3, v10
            v7 = iadd v0, v6
            v8 = load.i32 notrap v7
            v11 = iconst.i32 1
            v9 = iadd v3, v11
            jump block1(v9)
        block4 cold:
            trap user1
        block5:
            return v3
        }";

    #[test]
    fn index_check_under_the_same_loop_guard_folds() {
        let mut func = parse(GUARDED_INDEX);

        let folded = fold(&mut func);

        assert_eq!(folded, Folded { comparisons: 1, branches: 1, traps: 0 });
        verify(&func);
        let after = text(&func);
        assert!(!after.contains("brif v5"), "{after}");
        assert!(after.contains("jump block3"), "{after}");
    }

    /// `v3` is `v0` modulo `v1`, by `{remainder}`, and is checked against `{bound}`.
    fn remainder_check(remainder: &str, bound: &str) -> String {
        format!(
            "function u0:0(i32, i32, i32) -> i32 system_v {{
            block0(v0: i32, v1: i32, v2: i32):
                v3 = {remainder} v0, v1
                v4 = icmp ult v3, {bound}
                brif v4, block1, block2
            block1:
                return v3
            block2 cold:
                trap user1
            }}"
        )
    }

    #[test]
    fn index_that_is_a_remainder_by_the_length_is_in_bounds() {
        let mut func = parse(&remainder_check("urem", "v1"));

        let folded = fold(&mut func);

        assert_eq!(folded, Folded { comparisons: 1, branches: 1, traps: 0 });
        verify(&func);
        assert!(text(&func).contains("jump block1"), "{}", text(&func));
    }

    #[test]
    fn remainder_by_one_length_is_not_checked_against_another() {
        let mut func = parse(&remainder_check("urem", "v2"));

        let folded = fold(&mut func);

        assert_eq!(folded, Folded::default());
    }

    #[test]
    fn signed_remainder_may_be_negative_and_stays_checked() {
        let mut func = parse(&remainder_check("srem", "v1"));

        let folded = fold(&mut func);

        assert_eq!(folded, Folded::default());
    }

    #[test]
    fn remainder_check_is_kept_when_the_implied_part_is_off() {
        let mut func = parse(&remainder_check("urem", "v1"));

        let folded = fold_parts(&mut func, Parts { implied: false });

        assert_eq!(folded, Folded::default());
    }

    #[test]
    fn index_check_is_kept_when_the_implied_part_is_off() {
        let mut func = parse(GUARDED_INDEX);

        let folded = fold_parts(&mut func, Parts { implied: false });

        assert_eq!(folded, Folded::default());
    }

    #[test]
    fn branch_on_the_guards_own_value_folds() {
        // The form the mid-end leaves: one `icmp`, two branches on it.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = icmp ult v0, v1
                brif v2, block1, block3
            block1:
                brif v2, block2, block4
            block2:
                return v0
            block3:
                return v1
            block4 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded { comparisons: 0, branches: 1, traps: 0 });
        verify(&func);
    }

    #[test]
    fn check_on_the_false_arm_of_the_opposite_guard_folds() {
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = icmp uge v0, v1
                brif v2, block3, block1
            block1:
                v3 = icmp ugt v1, v0
                brif v3, block2, block4
            block2:
                return v0
            block3:
                return v1
            block4 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded { comparisons: 1, branches: 1, traps: 0 });
        verify(&func);
    }

    #[test]
    fn check_against_another_length_is_kept() {
        let mut func = parse(
            "function u0:0(i32, i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32, v2: i32):
                v3 = icmp ult v0, v1
                brif v3, block1, block3
            block1:
                v4 = icmp ult v0, v2
                brif v4, block2, block4
            block2:
                return v0
            block3:
                return v1
            block4 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded::default());
    }

    #[test]
    fn check_on_the_next_index_is_kept() {
        // `i < len` says nothing about `i + 1 < len`.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = icmp ult v0, v1
                brif v2, block1, block3
            block1:
                v5 = iconst.i32 1
                v3 = iadd v0, v5
                v4 = icmp ult v3, v1
                brif v4, block2, block4
            block2:
                return v0
            block3:
                return v1
            block4 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded::default());
    }

    #[test]
    fn check_after_a_join_the_guard_does_not_dominate_is_kept() {
        // block2 is reached with the guard true (from block1) and false (from block0).
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = icmp ult v0, v1
                brif v2, block1, block2
            block1:
                jump block2
            block2:
                v3 = icmp ult v0, v1
                brif v3, block3, block4
            block3:
                return v0
            block4 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded::default());
    }

    #[test]
    fn a_fact_of_one_arm_does_not_reach_the_other_arms_blocks() {
        // The true arm's fact must be forgotten before block2, which the false arm reaches.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = icmp ult v0, v1
                brif v2, block1, block2
            block1:
                return v0
            block2:
                v3 = icmp ule v1, v0
                brif v3, block3, block4
            block3:
                return v1
            block4 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        // In block2 the guard was false, so `v1 <= v0` is true: that fold is right. Nothing says it is false.
        assert_eq!(folded, Folded { comparisons: 1, branches: 1, traps: 0 });
        let after = text(&func);
        assert!(after.contains("jump block3"), "{after}");
        verify(&func);
    }

    #[test]
    fn a_branch_with_both_arms_on_one_block_says_nothing() {
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = icmp ult v0, v1
                brif v2, block1, block1
            block1:
                v3 = icmp ult v0, v1
                brif v3, block2, block3
            block2:
                return v0
            block3 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded::default());
    }

    #[test]
    fn signed_guard_does_not_fold_an_unsigned_check() {
        // `i <s len` holds for a negative `i`, which is a huge unsigned index.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = icmp slt v0, v1
                brif v2, block1, block3
            block1:
                v3 = icmp ult v0, v1
                brif v3, block2, block4
            block2:
                return v0
            block3:
                return v1
            block4 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded::default());
    }

    #[test]
    fn guard_against_a_constant_bounds_the_index_of_a_larger_table() {
        // Two different constants: the fact is carried by the range of the index, not by the pair of values.
        let mut func = parse(
            "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                v1 = iconst.i32 16
                v2 = icmp ult v0, v1
                brif v2, block1, block3
            block1:
                v3 = iconst.i32 32
                v4 = icmp ult v0, v3
                brif v4, block2, block4
            block2:
                return v0
            block3:
                return v1
            block4 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded { comparisons: 1, branches: 1, traps: 0 });
        verify(&func);
    }

    #[test]
    fn guard_against_a_constant_does_not_bound_a_smaller_table() {
        let mut func = parse(
            "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                v1 = iconst.i32 16
                v2 = icmp ult v0, v1
                brif v2, block1, block3
            block1:
                v3 = iconst.i32 8
                v4 = icmp ult v0, v3
                brif v4, block2, block4
            block2:
                return v0
            block3:
                return v1
            block4 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded::default());
    }

    #[test]
    fn negated_guard_is_followed_to_the_comparison() {
        // `brif (c ^ 1)` with `c` a comparison: the false arm has `c` true.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = icmp ult v0, v1
                v5 = iconst.i8 1
                v3 = bxor v2, v5
                brif v3, block3, block1
            block1:
                v4 = icmp ult v0, v1
                brif v4, block2, block4
            block2:
                return v0
            block3:
                return v1
            block4 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded { comparisons: 1, branches: 1, traps: 0 });
        verify(&func);
    }

    #[test]
    fn conditional_trap_that_passed_removes_the_same_trap_and_decides_the_check() {
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = icmp uge v0, v1
                trapnz v2, user1
                v3 = icmp ult v0, v1
                trapz v3, user1
                trapnz v2, user1
                return v0
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded { comparisons: 1, branches: 0, traps: 2 });
        verify(&func);
        let after = text(&func);
        assert_eq!(after.matches("trap").count(), 1, "{after}");
    }

    #[test]
    fn conditional_trap_before_its_condition_is_known_is_kept() {
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                v2 = icmp uge v0, v1
                trapnz v2, user1
                v3 = icmp ult v1, v0
                trapnz v3, user1
                return v0
            }",
        );

        let folded = fold(&mut func);

        // `v0 < v1` decides `v1 < v0` (false), so the second trap never fires; the first is the check itself.
        assert_eq!(folded, Folded { comparisons: 1, branches: 0, traps: 1 });
        let after = text(&func);
        assert!(after.contains("trapnz v2"), "{after}");
        verify(&func);
    }

    #[test]
    fn range_of_a_join_parameter_uses_what_each_arm_knew() {
        // On the true arm the index is below 16; the other arm passes 3. Both are below 16 at the join.
        let mut func = parse(
            "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                v1 = iconst.i32 16
                v2 = icmp ult v0, v1
                brif v2, block1, block2
            block1:
                jump block3(v0)
            block2:
                v3 = iconst.i32 3
                jump block3(v3)
            block3(v4: i32):
                v5 = iconst.i32 16
                v6 = icmp ult v4, v5
                brif v6, block4, block5
            block4:
                return v4
            block5 cold:
                trap user1
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded { comparisons: 1, branches: 1, traps: 0 });
        verify(&func);
    }

    #[test]
    fn loop_header_parameter_gets_no_range_from_its_entry_edge() {
        // The parameter starts at 0 but grows round the loop: `v3 < 1` is not decided.
        let mut func = parse(
            "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                v1 = iconst.i32 0
                jump block1(v1)
            block1(v3: i32):
                v4 = iconst.i32 1
                v5 = icmp ult v3, v4
                brif v5, block2, block3
            block2:
                v7 = iconst.i32 1
                v6 = iadd v3, v7
                jump block1(v6)
            block3:
                return v3
            }",
        );

        let folded = fold(&mut func);

        assert_eq!(folded, Folded::default());
    }
}
