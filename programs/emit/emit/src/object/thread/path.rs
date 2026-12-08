//! The blocks one edge goes through with every branch on the way decided by what the edge passed.

use super::known::{self, Decided};
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{Block, BlockCall, Function, Inst, InstructionData, Opcode, Value};

/// The most blocks one edge is taken through.
const MOST_BLOCKS: usize = 8;

/// One destination of one branch instruction: the instruction and the destination's place among those the
/// instruction names, in the order `branch_destination` gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Edge {
    pub(super) branch: Inst,
    pub(super) place: usize,
}

impl Edge {
    /// The block the edge enters and what it passes.
    pub(super) fn call(self, func: &Function) -> BlockCall {
        func.dfg.insts[self.branch].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)[self.place]
    }
}

/// One block on the way and the edge the walk leaves it by.
#[derive(Debug, Clone, Copy)]
pub(super) struct Through {
    pub(super) block: Block,
    pub(super) leaves: Edge,
}

/// The values a destination is passed, when each is a plain value; `None` for an edge that passes anything else.
pub(super) fn passed(func: &Function, call: BlockCall) -> Option<Vec<Value>> {
    call.args(&func.dfg.value_lists).map(|arg| arg.as_value()).collect()
}

/// Whether the instruction is copied onto the edge wherever it stands, in its order: it reads or writes memory,
/// may trap, calls, or has any number of results but one. Any other is copied only if its result is used.
pub(super) fn ordered(func: &Function, inst: Inst) -> bool {
    let opcode = func.dfg.insts[inst].opcode();
    let one_result = func.dfg.inst_results(inst).len() == 1;
    let touches = opcode.can_load() || opcode.can_store() || opcode.can_trap();
    let acts = opcode.is_call() || opcode.other_side_effects() || opcode.is_branch() || opcode.is_terminator();
    touches || acts || !one_result
}

/// The instructions of a block that an edge through it would have to copy or evaluate: all but `nop`s and the
/// terminator.
pub(super) fn body(func: &Function, block: Block) -> impl Iterator<Item = Inst> + '_ {
    let terminator = func.layout.last_inst(block);
    let insts = func.layout.block_insts(block).filter(move |&inst| Some(inst) != terminator);
    insts.filter(|&inst| func.dfg.insts[inst].opcode() != Opcode::Nop)
}

/// The destination of `terminator` the edge takes, given what it decided: a `jump`'s only one, or the one a
/// `brif` or `br_table` on a decided value goes to. The second field says whether a branch was decided.
fn taken(func: &Function, decided: &Decided, terminator: Inst) -> Option<(usize, bool)> {
    match func.dfg.insts[terminator] {
        InstructionData::Jump { .. } => Some((0, false)),
        InstructionData::Brif { arg, .. } => {
            let condition = known::of(func, decided, arg)?;
            if condition.least > 0 {
                Some((0, true))
            } else if condition.most == 0 {
                Some((1, true))
            } else {
                None
            }
        }
        InstructionData::BranchTable { arg, table, .. } => {
            let index = known::of(func, decided, arg)?;
            if index.least != index.most {
                return None;
            }
            // The default destination comes first, then the table's entries.
            let entries = func.dfg.jump_tables[table].as_slice().len();
            let place = match usize::try_from(index.least) {
                Ok(entry) if entry < entries => entry + 1,
                _ => 0,
            };
            Some((place, true))
        }
        _ => None,
    }
}

/// The blocks `edge` goes through up to the last branch that what it passes decides, in order; empty when it
/// decides none. No block on the way is a loop header (`headers`), the block the edge leaves, or met twice, and
/// the way holds at most `most_copies` instructions that must be copied.
pub(super) fn walk(
    func: &Function,
    headers: &SecondaryMap<Block, bool>,
    edge: Edge,
    most_copies: usize,
) -> Vec<Through> {
    let Some(from) = func.layout.inst_block(edge.branch) else {
        return Vec::new();
    };

    let mut decided = Decided::new();
    let mut way: Vec<Through> = Vec::new();
    let mut decided_through = 0;
    let mut copies = 0;
    let mut next = edge;
    while way.len() < MOST_BLOCKS {
        let call = next.call(func);
        let block = call.block(&func.dfg.value_lists);
        let met = way.iter().any(|through| through.block == block);
        let barred = block == from || headers[block] || met;
        if barred {
            break;
        }
        let Some(arguments) = passed(func, call) else {
            break;
        };
        let Some(terminator) = func.layout.last_inst(block) else {
            break;
        };

        // Every argument is read before any parameter is given its span: an edge may pass one parameter's old
        // value as another.
        let spans: Vec<_> = arguments.iter().map(|&argument| known::of(func, &decided, argument)).collect();
        for (&parameter, span) in func.dfg.block_params(block).iter().zip(spans) {
            if let Some(span) = span {
                decided.insert(parameter, span);
            }
        }
        for inst in body(func, block) {
            if ordered(func, inst) {
                copies += 1;
                continue;
            }
            if let Some(span) = known::of_inst(func, &decided, inst, known::DEPTH) {
                decided.insert(func.dfg.first_result(inst), span);
            }
        }
        if copies > most_copies {
            break;
        }

        let Some((place, branch_decided)) = taken(func, &decided, terminator) else {
            break;
        };
        next = Edge { branch: terminator, place };
        way.push(Through { block, leaves: next });
        if branch_decided {
            decided_through = way.len();
        }
    }
    way.truncate(decided_through);
    way
}
