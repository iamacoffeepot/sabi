//! Diamond flattening: a two-way branch whose sides only pick what the block where they meet is given becomes a
//! `select`, and the branch a jump.
//!
//! `if c { 3 } else { 7 }`, a `bool` made by a `match`, and the two arms a threaded edge left behind reach this
//! program as a `brif` whose two destinations hold constants and jump to one block, passing them. Read through
//! such blocks (`arms.rs`), each side of the branch gives every parameter of that block a constant or a value
//! that is already computed. Where the two sides give the same, the parameter is that; where they differ, it is a
//! `select` on the branch's condition. A branch whose sides differ in nothing is the commonest case and costs
//! nothing: a block that only forwards, entered from both sides, is passed by.
//!
//! **What it never does.** It moves no instruction: both operands of a `select` are constants or values computed
//! before the branch, so nothing runs that did not run before, and nothing that could trap is ever reached
//! sooner. The blocks passed by stay for their other edges, and go with the removal of blocks nothing enters.
//!
//! **Truth values.** `select c, 1, 0` is `c` itself when `c` is known to be zero or one, and a compare with zero
//! otherwise; `select c, 0, 1` is the compare the other way. Cranelift's mid-end has the same rules, and this
//! step runs after its last run by default. Such a pick is no `select`, and costs no more than the branch did.
//!
//! **The budget.** A branch that needs more `select`s than [`Limits::selects`] is left: each computes both of
//! its operands and reads the condition again, where the branch ran one side, which is one WebAssembly
//! instruction more a run for each.

use super::arms::{self, Given, Outcome, Uses};
use super::thread;
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    Block, BlockArg, BlockCall, Function, Inst, InstBuilder, InstructionData, Opcode, Type, Value, types,
};

/// The numbers the pass decides by.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// The most `select`s written for one branch. A truth value is none.
    pub(super) selects: usize,
}

/// What the pass did to one function.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Flattened {
    /// Branches that became jumps.
    pub(super) branches: usize,
    /// Values written to pick between what the two sides gave: `select`s and truth values.
    pub(super) picks: usize,
}

/// A branch as it is to be written: a jump to `join`, each parameter given what both sides gave or a pick
/// between the two.
struct Diamond {
    condition: Value,
    join: Block,
    taken: Vec<Given>,
    not_taken: Vec<Given>,
}

/// Flattens every two-way branch of the function whose sides only pick values for the block where they meet.
/// The blocks nothing enters any more are left in the layout.
pub(super) fn flatten(func: &mut Function, limits: Limits) -> Flattened {
    let mut flattened = Flattened::default();
    let branches: Vec<Inst> = func.layout.blocks().filter_map(|block| candidate(func, block)).collect();
    if branches.is_empty() {
        return flattened;
    }

    let mut uses = Uses::of(func);
    for branch in branches {
        let Some(diamond) = diamond(func, &uses, branch, limits) else {
            continue;
        };
        flattened.branches += 1;
        flattened.picks += write(func, branch, &diamond);
        // The picks read values the sides did, and the sides may be blocks a later branch would pass by.
        uses = Uses::of(func);
    }
    flattened
}

/// The block's last instruction, when it is a two-way branch that can have sides to read through: both go to
/// one block, or one goes to a block that only passes constants on. Any other branch costs only this look.
fn candidate(func: &Function, block: Block) -> Option<Inst> {
    let last = func.layout.last_inst(block)?;
    let InstructionData::Brif { blocks: [then, otherwise], .. } = func.dfg.insts[last] else {
        return None;
    };
    let then = then.block(&func.dfg.value_lists);
    let otherwise = otherwise.block(&func.dfg.value_lists);
    let passes_on = |block: Block| arms::passes_on(func, block).is_some();
    (then == otherwise || passes_on(then) || passes_on(otherwise)).then_some(last)
}

/// Whether a `select` can pick a value of the type: a scalar integer of at most 64 bits or a float the target
/// has.
fn picks(ty: Type) -> bool {
    let integer = ty.is_int() && ty.bits() <= u64::BITS;
    integer || ty == types::F32 || ty == types::F64
}

/// The type of what a side gives.
fn type_of(func: &Function, given: Given) -> Type {
    match given {
        Given::Constant { ty, .. } => ty,
        Given::Value(value) => func.dfg.value_type(value),
    }
}

fn diamond(func: &Function, uses: &Uses, branch: Inst, limits: Limits) -> Option<Diamond> {
    let InstructionData::Brif { arg, blocks: [then, otherwise], .. } = func.dfg.insts[branch] else {
        return None;
    };
    let reads = |call: BlockCall| arms::outcome(func, uses, call);
    let Outcome { join, given: taken } = reads(then)?;
    let Outcome { join: other_join, given: not_taken } = reads(otherwise)?;
    let meet = join == other_join && taken.len() == not_taken.len();
    if !meet {
        return None;
    }

    let condition = func.dfg.resolve_aliases(arg);
    let differing = taken.iter().zip(&not_taken).filter(|(one, other)| one != other);
    let pickable = differing.clone().all(|(&one, _)| picks(type_of(func, one)));
    let selects = differing.filter(|&(&one, &other)| truth(func, condition, one, other).is_none());
    let within_budget = selects.count() <= limits.selects;
    (pickable && within_budget).then_some(Diamond { condition, join, taken, not_taken })
}

/// Writes the diamond's jump in place of `branch`, with the picks before it. Returns how many picks.
fn write(func: &mut Function, branch: Inst, diamond: &Diamond) -> usize {
    let location = func.srcloc(branch);
    let mut cursor = FuncCursor::new(func).at_inst(branch).with_srcloc(location);
    let mut picks = 0;
    let mut given: Vec<BlockArg> = Vec::with_capacity(diamond.taken.len());
    for (&taken, &not_taken) in diamond.taken.iter().zip(&diamond.not_taken) {
        let value = match taken == not_taken {
            true => written(&mut cursor, taken),
            false => {
                picks += 1;
                pick(&mut cursor, diamond.condition, taken, not_taken)
            }
        };
        given.push(BlockArg::Value(value));
    }
    let destination = cursor.func.dfg.block_call(diamond.join, &given);
    cursor.func.dfg.insts[branch] = InstructionData::Jump { opcode: Opcode::Jump, destination };
    picks
}

/// What a side gives, as a value at the cursor.
fn written(cursor: &mut FuncCursor<'_>, given: Given) -> Value {
    match given {
        Given::Value(value) => value,
        Given::Constant { bits, ty } => cursor.ins().iconst(ty, (bits & arms::mask(ty)).cast_signed()),
    }
}

/// When the two sides give the truth values one and zero: whether one is given when the condition is not zero,
/// and the type of the two. `None` for any other two values, and for a condition wider than 64 bits, which has
/// no zero to be compared with.
fn truth(func: &Function, condition: Value, taken: Given, not_taken: Given) -> Option<(bool, Type)> {
    let compares = func.dfg.value_type(condition).bits() <= u64::BITS;
    let truth = match (taken, not_taken) {
        (Given::Constant { bits: 1, ty }, Given::Constant { bits: 0, .. }) => Some((true, ty)),
        (Given::Constant { bits: 0, ty }, Given::Constant { bits: 1, .. }) => Some((false, ty)),
        _ => None,
    };
    truth.filter(|_| compares)
}

/// Writes the value that is `taken` when the condition is not zero and `not_taken` when it is.
fn pick(cursor: &mut FuncCursor<'_>, condition: Value, taken: Given, not_taken: Given) -> Value {
    let Some((when_set, ty)) = truth(cursor.func, condition, taken, not_taken) else {
        let taken = written(cursor, taken);
        let not_taken = written(cursor, not_taken);
        return cursor.ins().select(condition, taken, not_taken);
    };

    let condition_type = cursor.func.dfg.value_type(condition);
    let zero_or_one = thread::greatest(cursor.func, condition).is_some_and(|greatest| greatest <= 1);
    let flag = match (when_set, zero_or_one) {
        (true, true) => condition,
        (true, false) => {
            let zero = cursor.ins().iconst(condition_type, 0);
            cursor.ins().icmp(IntCC::NotEqual, condition, zero)
        }
        (false, _) => {
            let zero = cursor.ins().iconst(condition_type, 0);
            cursor.ins().icmp(IntCC::Equal, condition, zero)
        }
    };
    let flag_type = cursor.func.dfg.value_type(flag);
    match flag_type.bits().cmp(&ty.bits()) {
        std::cmp::Ordering::Less => cursor.ins().uextend(ty, flag),
        std::cmp::Ordering::Equal => flag,
        std::cmp::Ordering::Greater => cursor.ins().ireduce(ty, flag),
    }
}

#[cfg(test)]
mod tests {
    use super::super::interpret;
    use super::*;
    use cranelift_codegen::Context;
    use cranelift_codegen::settings::{self, Flags};

    fn parse(text: &str) -> Function {
        cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
    }

    /// The function after the pass with at most `selects` picks a branch, with the blocks nothing enters removed
    /// as the step does, and checked.
    fn flattened_within(text: &str, selects: usize) -> (Flattened, Function) {
        let mut context = Context::for_function(parse(text));
        let flattened = flatten(&mut context.func, Limits { selects });

        let flags = Flags::new(settings::builder());
        context.compute_cfg();
        context.compute_domtree();
        context.eliminate_unreachable_code(&flags).unwrap();
        cranelift_codegen::verify_function(&context.func, &flags).unwrap();
        (flattened, context.func)
    }

    fn count(func: &Function, opcode: Opcode) -> usize {
        let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
        instructions.filter(|&inst| func.dfg.insts[inst].opcode() == opcode).count()
    }

    /// Checks that the function gives the same before and after the pass, for conditions that are zero, one
    /// and neither.
    fn assert_same(text: &str, after: &Function) {
        let before = parse(text);
        for condition in [0, 1, 2, 0x100, u64::from(u32::MAX)] {
            let arguments = [condition, 40, 50];
            let arguments = &arguments[..before.signature.params.len()];
            let expected = interpret::run(&before, &[], arguments);
            assert_eq!(interpret::run(after, &[], arguments), expected, "condition {condition}");
        }
    }

    /// `if c { 3 } else { 7 }`, with a value both sides pass on.
    const PICKS_A_CONSTANT: &str = "function u0:0(i32, i32) -> i32, i32 system_v {
        block0(v0: i32, v1: i32):
            brif v0, block1, block2
        block1:
            v2 = iconst.i32 3
            jump block3(v2, v1)
        block2:
            v3 = iconst.i32 7
            jump block3(v3, v1)
        block3(v4: i32, v5: i32):
            return v4, v5
        }";

    /// Would catch the operands of the `select` the wrong way round, and a pick written for a parameter both
    /// sides give the same.
    #[test]
    fn a_branch_whose_sides_pick_constants_is_a_select() {
        let (flattened, func) = flattened_within(PICKS_A_CONSTANT, 1);
        assert_eq!(flattened, Flattened { branches: 1, picks: 1 });
        assert_eq!((count(&func, Opcode::Brif), count(&func, Opcode::Select)), (0, 1));
        assert_eq!(func.layout.blocks().count(), 2);
        assert_same(PICKS_A_CONSTANT, &func);
    }

    /// Would catch a truth value taken from a condition that is not zero or one as it is (`2` is true and is
    /// not `1`), the inverted pick written as the plain one, and a truth value counted against the budget of
    /// `select`s, which it is none of.
    #[test]
    fn a_pick_between_one_and_zero_is_the_condition_as_a_truth_value() {
        let narrow = PICKS_A_CONSTANT.replace("iconst.i32 3", "iconst.i32 1").replace("iconst.i32 7", "iconst.i32 0");
        let (flattened, func) = flattened_within(&narrow, 0);
        assert_eq!(flattened, Flattened { branches: 1, picks: 1 });
        assert_eq!((count(&func, Opcode::Select), count(&func, Opcode::Icmp)), (0, 1));
        assert_same(&narrow, &func);

        let inverted = PICKS_A_CONSTANT.replace("iconst.i32 3", "iconst.i32 0").replace("iconst.i32 7", "iconst.i32 1");
        let (_, func) = flattened_within(&inverted, 1);
        assert_eq!((count(&func, Opcode::Select), count(&func, Opcode::Icmp)), (0, 1));
        assert_same(&inverted, &func);

        // A condition that is a compare's result is zero or one already, and is widened as it is.
        let compared = narrow.replace("brif v0, block1, block2", "v9 = icmp eq v0, v1\n brif v9, block1, block2");
        let (_, func) = flattened_within(&compared, 1);
        assert_eq!((count(&func, Opcode::Select), count(&func, Opcode::Icmp)), (0, 1));
        assert_same(&compared, &func);
    }

    /// Both sides reach the join through blocks that only forward, and give it the same.
    const DIFFERS_IN_NOTHING: &str = "function u0:0(i32, i32) -> i32 system_v {
        block0(v0: i32, v1: i32):
            brif v0, block1, block2(v1)
        block1:
            jump block2(v1)
        block2(v2: i32):
            jump block3(v2)
        block3(v3: i32):
            return v3
        }";

    /// Would catch a forwarding block's parameter passed on as itself where it stands for what the edge gave it,
    /// and a branch kept that decides nothing.
    #[test]
    fn a_branch_whose_sides_differ_in_nothing_is_a_jump_past_the_blocks_that_only_forward() {
        let (flattened, func) = flattened_within(DIFFERS_IN_NOTHING, 1);
        assert_eq!(flattened, Flattened { branches: 1, picks: 0 });
        assert_eq!(count(&func, Opcode::Brif), 0);
        assert_eq!(func.layout.blocks().count(), 2);
        assert_same(DIFFERS_IN_NOTHING, &func);
    }

    /// Would catch the budget not kept: each pick computes both of its operands, so a branch whose sides differ
    /// in more parameters than the limit stays a branch.
    #[test]
    fn a_branch_whose_sides_differ_in_more_than_the_budget_is_left() {
        let two = PICKS_A_CONSTANT.replace("jump block3(v2, v1)", "jump block3(v2, v2)");
        let (flattened, func) = flattened_within(&two, 1);
        assert_eq!(flattened, Flattened::default());
        assert_eq!(count(&func, Opcode::Brif), 1);

        let (flattened, func) = flattened_within(&two, 2);
        assert_eq!(flattened, Flattened { branches: 1, picks: 2 });
        assert_same(&two, &func);
    }

    /// Would catch an instruction run on a path that did not run it: a side that divides can trap, and may only
    /// run when the branch takes it.
    #[test]
    fn a_side_that_computes_is_left_where_the_branch_guards_it() {
        let divides = PICKS_A_CONSTANT.replace("v2 = iconst.i32 3", "v2 = udiv v1, v0");
        let (flattened, func) = flattened_within(&divides, 1);
        assert_eq!(flattened, Flattened::default());
        assert_eq!(count(&func, Opcode::Brif), 1);
        assert_same(&divides, &func);
    }
}
