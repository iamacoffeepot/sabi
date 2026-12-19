//! The switches the pass reads: a `br_table`, and a ladder of tests of one value against constants.
//!
//! Both are read as the same thing ([`Switch`]): a value, a destination for each key of a run of neighbouring
//! keys, and a destination for every other value.
//!
//! **A ladder** is how Cranelift's `Switch` writes cases that do not neighbour each other, and how a chain of
//! `if x == 3 { .. } else if x == 7 { .. }` arrives: a block ends in a `brif` on `icmp eq x, K` (or `ne`, with the
//! arms the other way round), and the arm for "not this one" is a block that holds only the next such test of
//! the same `x`. A rung is read only when nothing outside it reads the values it defines, so that a branch which
//! no longer runs it leaves nothing undefined; the rung itself stays for any other edge that enters it.
//!
//! The limits on a ladder's shape are those of Rattle's `expand` pass (`MIN_CASES`, `MAX_ROWS` and `MAX_SPREAD`
//! in `expand/src/picks.rt`, Apache-2.0, Copyright 2026 Anthropic PBC).

use super::super::arms::{self, Uses};
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{Block, BlockCall, Function, Inst, InstructionData, Opcode, Value, ValueDef};

/// The most rows a lookup has, a table's or a ladder's.
pub(super) const MOST_ROWS: usize = 512;

/// The fewest tests that make a ladder worth a lookup: two tests cost no more than the lookup's range test.
const FEWEST_RUNGS: usize = 3;

/// A ladder's keys may be spread over at most this many rows a key.
const MOST_ROWS_A_RUNG: u64 = 12;

/// The most rungs read. A longer ladder is cut there: what is left of it is where every other value goes.
const MOST_RUNGS: usize = 64;

/// A branch on one value's number.
#[derive(Debug, Clone)]
pub(super) struct Switch {
    /// The value whose number picks the destination.
    pub(super) on: Value,
    /// The least key.
    pub(super) first_key: u64,
    /// Where each key from `first_key` on goes. `None` is a key between two of a ladder's, which goes where
    /// every other value does.
    pub(super) rows: Vec<Option<BlockCall>>,
    /// Where a value with no row goes.
    pub(super) otherwise: BlockCall,
    /// The values a ladder's first test defines, which nothing reads once the lookup has taken its place.
    pub(super) tests: Vec<Value>,
    /// The blocks of a ladder's tests after the first, which the lookup no longer enters.
    pub(super) rungs: Vec<Block>,
}

/// Whether the block's last instruction is a `br_table` or a test a ladder could begin with: what is worth a
/// [`read`].
pub(super) fn begins(func: &Function, block: Block) -> bool {
    let Some(last) = func.layout.last_inst(block) else {
        return false;
    };
    match func.dfg.insts[last] {
        InstructionData::BranchTable { .. } => true,
        InstructionData::Brif { .. } => rung(func, last).is_some(),
        _ => false,
    }
}

/// The switch the block's last instruction is or begins.
pub(super) fn read(func: &Function, uses: &Uses, block: Block) -> Option<Switch> {
    let last = func.layout.last_inst(block)?;
    match func.dfg.insts[last] {
        InstructionData::BranchTable { arg, table, .. } => {
            let table = &func.dfg.jump_tables[table];
            let rows: Vec<Option<BlockCall>> = table.as_slice().iter().copied().map(Some).collect();
            let fits = !rows.is_empty() && rows.len() <= MOST_ROWS;
            let otherwise = table.default_block();
            fits.then(|| Switch { on: arg, first_key: 0, rows, otherwise, tests: Vec::new(), rungs: Vec::new() })
        }
        InstructionData::Brif { .. } => ladder(func, uses, last),
        _ => None,
    }
}

/// One test of a ladder: the value tested, the key, and where the branch goes for the key and for any other
/// number.
struct Rung {
    on: Value,
    key: u64,
    hit: BlockCall,
    miss: BlockCall,
    /// The value the `brif` reads.
    test: Value,
}

/// The test the `brif` `branch` makes, when it compares a value with a constant for equality.
fn rung(func: &Function, branch: Inst) -> Option<Rung> {
    let InstructionData::Brif { arg, blocks: [then, otherwise], .. } = func.dfg.insts[branch] else {
        return None;
    };
    let test = func.dfg.resolve_aliases(arg);
    let ValueDef::Result(compare, _) = func.dfg.value_def(test) else {
        return None;
    };
    let InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args: [on, key] } = func.dfg.insts[compare] else {
        return None;
    };
    let on = func.dfg.resolve_aliases(on);
    let key = arms::constant(func, key)?;
    let narrow_enough = func.dfg.value_type(on).bits() <= u64::BITS;
    // A `brif` takes its first destination when the test holds.
    let (hit, miss) = match cond {
        IntCC::Equal => (then, otherwise),
        IntCC::NotEqual => (otherwise, then),
        _ => return None,
    };
    narrow_enough.then_some(Rung { on, key, hit, miss, test })
}

/// Whether the block is nothing but one more test: it takes no parameters and holds only constants, compares
/// and its branch, and nothing outside it reads what it defines.
fn only_tests(func: &Function, uses: &Uses, block: Block) -> bool {
    let takes_nothing = func.dfg.block_params(block).is_empty();
    let last = func.layout.last_inst(block);
    let only_compares = func.layout.block_insts(block).filter(|&inst| Some(inst) != last).all(|inst| {
        let opcode = func.dfg.insts[inst].opcode();
        matches!(opcode, Opcode::Iconst | Opcode::Icmp | Opcode::Nop)
    });
    takes_nothing && only_compares && uses.confines(func, block)
}

/// The ladder that starts at the `brif` `first`, when it is long and dense enough.
fn ladder(func: &Function, uses: &Uses, first: Inst) -> Option<Switch> {
    let top = rung(func, first)?;
    let on = top.on;
    let tests = if uses.of_value(func, top.test) == 1 {
        vec![top.test]
    } else {
        Vec::new()
    };

    let mut cases: Vec<(u64, BlockCall)> = vec![(top.key, top.hit)];
    let mut otherwise = top.miss;
    let mut rungs = Vec::new();
    for _ in 1..MOST_RUNGS {
        let next = otherwise.block(&func.dfg.value_lists);
        let passes_nothing = otherwise.args(&func.dfg.value_lists).next().is_none();
        // A ladder that leads back into itself is read once round.
        let read_already = rungs.contains(&next) || func.layout.inst_block(first) == Some(next);
        if !passes_nothing || read_already || !only_tests(func, uses, next) {
            break;
        }
        let below = func.layout.last_inst(next).and_then(|branch| rung(func, branch));
        let Some(below) = below.filter(|below| below.on == on) else {
            break;
        };
        // A key tested twice goes where its first test sends it.
        let tested = cases.iter().any(|&(key, _)| key == below.key);
        if !tested {
            cases.push((below.key, below.hit));
        }
        otherwise = below.miss;
        rungs.push(next);
    }

    let first_key = cases.iter().map(|&(key, _)| key).min()?;
    let last_key = cases.iter().map(|&(key, _)| key).max()?;
    let spread = last_key - first_key;
    let tested = cases.len() as u64;
    let dense = cases.len() >= FEWEST_RUNGS && spread < MOST_ROWS as u64 && spread < MOST_ROWS_A_RUNG * tested;
    if !dense {
        return None;
    }

    let mut rows = vec![None; spread as usize + 1];
    for (key, hit) in cases {
        rows[(key - first_key) as usize] = Some(hit);
    }
    Some(Switch { on, first_key, rows, otherwise, tests, rungs })
}
