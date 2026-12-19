//! What an edge gives the block it ends at, read through the blocks on the way that do nothing else.
//!
//! An arm of a `match` that only picks a number reaches this program as a block that holds constants and jumps to
//! the block where the arms meet, passing them. Lookup tables (`columns/`) and diamond flattening (`diamonds.rs`)
//! both ask the same question of a branch destination: where does it end, and with which values? [`outcome`]
//! answers it, and both passes then leave the blocks on the way out by pointing the branch past them.
//!
//! **What may be passed by.** A block that holds only `iconst`s and ends in a `jump` ([`passes_on`]), and whose
//! values nothing outside it reads ([`Uses::confines`]): the block does nothing but name what its jump passes, so
//! a branch that enters it may go where it jumps instead. Such a block stays in the function for its other edges.
//!
//! **What a value read this way is.** A constant, wherever it is defined, or a value defined outside the blocks
//! passed by. Such a value's definition dominates the last of them, and so every block that leads there: it is
//! there to read at the branch the walk started from.

use cranelift_codegen::entity::SecondaryMap;
#[cfg(test)]
use cranelift_codegen::ir::types;
use cranelift_codegen::ir::{
    Block, BlockCall, Function, Inst, InstructionData, Opcode, TrapCode, Type, Value, ValueDef,
};

/// The most blocks one edge is read through. Three is an arm, the block a threaded edge left behind it and the
/// block a split critical edge adds; a longer chain is left as it is.
const MOST_BLOCKS_PASSED: usize = 4;

/// One value an edge gives the block it ends at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Given {
    /// An integer constant of the type, its bits above the type's width zero.
    Constant { bits: u64, ty: Type },
    /// A value defined before the branch the edge leaves.
    Value(Value),
}

/// Where an edge ends once the blocks that only pass constants on are left out, and what it gives that block's
/// parameters, in their order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Outcome {
    pub(super) join: Block,
    pub(super) given: Vec<Given>,
}

/// How many times each value is read in the function, by an instruction or a branch argument.
pub(super) struct Uses {
    counts: SecondaryMap<Value, u32>,
}

impl Uses {
    /// The counts of the function as it is. A pass that adds a read counts again before it asks.
    pub(super) fn of(func: &Function) -> Self {
        let mut counts: SecondaryMap<Value, u32> = SecondaryMap::new();
        counts.resize(func.dfg.num_values());
        for block in func.layout.blocks() {
            for inst in func.layout.block_insts(block) {
                for value in func.dfg.inst_values(inst) {
                    counts[func.dfg.resolve_aliases(value)] += 1;
                }
            }
        }
        Self { counts }
    }

    /// How many times the value is read.
    pub(super) fn of_value(&self, func: &Function, value: Value) -> u32 {
        self.counts[func.dfg.resolve_aliases(value)]
    }

    /// Whether every read of every value the block defines is in the block itself: nothing is lost to the rest
    /// of the function when an edge no longer runs it.
    pub(super) fn confines(&self, func: &Function, block: Block) -> bool {
        let mut inside: Vec<Value> = Vec::new();
        for inst in func.layout.block_insts(block) {
            inside.extend(func.dfg.inst_values(inst).map(|value| func.dfg.resolve_aliases(value)));
        }
        let read_inside = |value: Value| inside.iter().filter(|&&read| read == value).count() as u32;
        let confined = |&value: &Value| self.counts[value] == read_inside(value);

        let parameters = func.dfg.block_params(block).iter();
        let mut results = func.layout.block_insts(block).flat_map(|inst| func.dfg.inst_results(inst));
        parameters.clone().all(confined) && results.all(confined)
    }
}

/// The integer constant a value is, with its bits above the type's width zero.
pub(super) fn constant(func: &Function, value: Value) -> Option<u64> {
    let value = func.dfg.resolve_aliases(value);
    let ValueDef::Result(inst, _) = func.dfg.value_def(value) else {
        return None;
    };
    let InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } = func.dfg.insts[inst] else {
        return None;
    };
    Some(imm.bits() as u64 & mask(func.dfg.value_type(value)))
}

/// The bits a value of the integer type holds, all set.
pub(super) fn mask(ty: Type) -> u64 {
    match ty.bits() {
        bits if bits >= u64::BITS => u64::MAX,
        bits => (1 << bits) - 1,
    }
}

/// What a value is at the branch an edge leaves.
fn given(func: &Function, value: Value) -> Given {
    let value = func.dfg.resolve_aliases(value);
    match constant(func, value) {
        Some(bits) => Given::Constant { bits, ty: func.dfg.value_type(value) },
        None => Given::Value(value),
    }
}

/// The jump a block ends in, when the block holds nothing else but integer constants.
pub(super) fn passes_on(func: &Function, block: Block) -> Option<BlockCall> {
    let last = func.layout.last_inst(block)?;
    let InstructionData::Jump { destination, .. } = func.dfg.insts[last] else {
        return None;
    };
    let only_constants = func.layout.block_insts(block).filter(|&inst| inst != last).all(|inst| {
        let opcode = func.dfg.insts[inst].opcode();
        opcode == Opcode::Iconst || opcode == Opcode::Nop
    });
    only_constants.then_some(destination)
}

/// The values a block call passes, or `None` when one of them is not a value (an exception's payload).
fn passed(func: &Function, call: BlockCall) -> Option<Vec<Value>> {
    let arguments = call.args(&func.dfg.value_lists);
    arguments.map(|argument| argument.as_value().map(|value| func.dfg.resolve_aliases(value))).collect()
}

/// Where the edge `call` ends and what it gives, read through at most [`MOST_BLOCKS_PASSED`] blocks that only
/// pass constants on. `None` when the call passes something other than values.
pub(super) fn outcome(func: &Function, uses: &Uses, call: BlockCall) -> Option<Outcome> {
    let mut join = call.block(&func.dfg.value_lists);
    let mut values = passed(func, call)?;
    for _ in 0..MOST_BLOCKS_PASSED {
        let Some(onward) = passes_on(func, join) else {
            break;
        };
        let entry = func.layout.entry_block() == Some(join);
        if entry || !uses.confines(func, join) {
            break;
        }
        let Some(next) = passed(func, onward) else {
            break;
        };
        // A parameter of the block passed by is what this edge gave it.
        let parameters = func.dfg.block_params(join);
        let through = |value: Value| match parameters.iter().position(|&parameter| parameter == value) {
            Some(place) => values[place],
            None => value,
        };
        values = next.into_iter().map(through).collect();
        join = onward.block(&func.dfg.value_lists);
    }
    let given = values.into_iter().map(|value| given(func, value)).collect();
    Some(Outcome { join, given })
}

/// Whether the block holds only `trap user1`, which `rustc_codegen_cranelift` writes for MIR's `Unreachable`:
/// running it is undefined behaviour in Rust, so a branch into it may go anywhere. The lowering reads the same
/// mark (`lower_unreachable_edges`).
pub(super) fn is_unreachable(func: &Function, block: Block) -> bool {
    let mut insts = func.layout.block_insts(block);
    let first = insts.next();
    let alone = insts.next().is_none();
    let marks_unreachable = |inst: Inst| match func.dfg.insts[inst] {
        InstructionData::Trap { code, .. } => TrapCode::user(1) == Some(code),
        _ => false,
    };
    alone && first.is_some_and(marks_unreachable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_codegen::entity::EntityRef;

    fn parse(text: &str) -> Function {
        cranelift_reader::parse_functions(text).unwrap().pop().unwrap()
    }

    /// Where the `place`th destination of the entry block's branch ends.
    fn outcome_of(func: &Function, place: usize) -> Outcome {
        let entry = func.layout.entry_block().unwrap();
        let branch = func.layout.last_inst(entry).unwrap();
        let calls = func.dfg.insts[branch].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
        outcome(func, &Uses::of(func), calls[place]).unwrap()
    }

    /// Would catch a block's parameter passed on as itself where it stands for what the edge gave the block, and
    /// a constant read as the value that holds it.
    #[test]
    fn an_edge_is_read_through_blocks_that_only_pass_constants_on() {
        let func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                brif v0, block1(v1), block2
            block1(v2: i32):
                v3 = iconst.i8 -1
                jump block3(v2, v3)
            block2:
                trap user1
            block3(v4: i32, v5: i8):
                return v4
            }",
        );
        let read = outcome_of(&func, 0);
        assert_eq!(read.join, Block::new(3));
        assert_eq!(read.given, [Given::Value(Value::new(1)), Given::Constant { bits: 0xFF, ty: types::I8 }]);
        assert!(is_unreachable(&func, Block::new(2)) && !is_unreachable(&func, Block::new(3)));
    }

    /// Would catch a block left out of an edge's way while a block further on reads what it defines: the edge
    /// would reach that read with the value never made.
    #[test]
    fn a_block_whose_values_are_read_outside_it_is_not_passed_by() {
        let func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                brif v0, block1(v1), block2
            block1(v2: i32):
                jump block3
            block2:
                trap user1
            block3:
                return v2
            }",
        );
        assert_eq!(outcome_of(&func, 0), Outcome { join: Block::new(1), given: vec![Given::Value(Value::new(1))] });
    }
}
