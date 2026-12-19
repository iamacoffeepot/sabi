//! Runs a function of integers, for the tests of the passes that rewrite branches (`columns/`, `diamonds.rs`).
//!
//! Those passes promise that a function gives what it gave before for every input, and a test that only reads
//! the shape of what a pass wrote says nothing of a shift by the wrong amount or a row read one too far. The
//! tests run the function before and after on every key instead. Only the instructions those passes read and
//! write are run; any other panics.

use super::columns::Table;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    Block, BlockCall, ExternalName, Function, GlobalValueData, InstructionData, Opcode, Type, Value,
};
use std::collections::BTreeMap;

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Ended {
    Returned(Vec<u64>),
    Trapped,
}

/// The most branches one run takes: no function the tests run loops.
const MOST_BRANCHES: usize = 64;

/// How far apart the tables lie, so that a read past the end of one is in no other.
const TABLE_SPACING_BYTES: u64 = 1 << 16;

struct Run<'a> {
    func: &'a Function,
    tables: &'a [Table],
    values: BTreeMap<Value, u64>,
}

fn mask(ty: Type) -> u64 {
    u64::MAX >> (u64::BITS - ty.bits())
}

impl Run<'_> {
    fn get(&self, value: Value) -> u64 {
        self.values[&self.func.dfg.resolve_aliases(value)]
    }

    fn set(&mut self, value: Value, bits: u64) {
        self.values.insert(value, bits & mask(self.func.dfg.value_type(value)));
    }

    /// Gives the block's parameters what the call passes, and returns the block.
    fn enter(&mut self, call: BlockCall) -> Block {
        let pool = &self.func.dfg.value_lists;
        let block = call.block(pool);
        let passed: Vec<u64> = call.args(pool).map(|argument| self.get(argument.as_value().unwrap())).collect();
        for (&parameter, bits) in self.func.dfg.block_params(block).iter().zip(passed) {
            self.set(parameter, bits);
        }
        block
    }

    /// The address a `symbol_value` of the table gives: tables lie [`TABLE_SPACING_BYTES`] apart from the first.
    fn address(&self, table: usize) -> u64 {
        TABLE_SPACING_BYTES * (table as u64 + 1)
    }

    /// The bytes at the address, least significant first. Panics when a byte is in no table.
    fn read(&self, address: u64, count_bytes: u64) -> u64 {
        let table = (address / TABLE_SPACING_BYTES) as usize - 1;
        let offset = (address % TABLE_SPACING_BYTES) as usize;
        let bytes = &self.tables[table].bytes[offset..offset + count_bytes as usize];
        bytes.iter().rev().fold(0, |bits, &byte| bits << 8 | u64::from(byte))
    }
}

/// Runs the function on the arguments. A `symbol_value` must name one of `tables`.
pub(super) fn run(func: &Function, tables: &[Table], arguments: &[u64]) -> Ended {
    let mut run = Run { func, tables, values: BTreeMap::new() };
    let mut block = func.layout.entry_block().unwrap();
    for (&parameter, &bits) in func.dfg.block_params(block).iter().zip(arguments) {
        run.set(parameter, bits);
    }

    for _ in 0..MOST_BRANCHES {
        for inst in func.layout.block_insts(block) {
            let result = func.dfg.inst_results(inst).first().copied();
            let ty = result.map(|result| func.dfg.value_type(result));
            let bits = match func.dfg.insts[inst] {
                InstructionData::NullAry { opcode: Opcode::Nop } => continue,
                InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => imm.bits().cast_unsigned(),
                InstructionData::Unary { opcode: Opcode::Uextend | Opcode::Ireduce, arg } => run.get(arg),
                InstructionData::Binary { opcode, args: [one, other] } => {
                    let (one, other) = (run.get(one), run.get(other));
                    let width = u64::from(ty.unwrap().bits());
                    match opcode {
                        Opcode::Iadd => one.wrapping_add(other),
                        Opcode::Isub => one.wrapping_sub(other),
                        Opcode::Imul => one.wrapping_mul(other),
                        Opcode::Band => one & other,
                        Opcode::Ishl => one << (other % width),
                        Opcode::Ushr => one >> (other % width),
                        Opcode::Udiv if other == 0 => return Ended::Trapped,
                        Opcode::Udiv => one / other,
                        _ => panic!("the tests' runner has no `{opcode}`"),
                    }
                }
                InstructionData::IntCompare { cond, args: [one, other], .. } => {
                    let (one, other) = (run.get(one), run.get(other));
                    let holds = match cond {
                        IntCC::Equal => one == other,
                        IntCC::NotEqual => one != other,
                        IntCC::UnsignedLessThan => one < other,
                        _ => panic!("the tests' runner has no `icmp {cond}`"),
                    };
                    u64::from(holds)
                }
                InstructionData::Ternary { opcode: Opcode::Select, args: [condition, taken, not_taken] } => {
                    match run.get(condition) {
                        0 => run.get(not_taken),
                        _ => run.get(taken),
                    }
                }
                InstructionData::UnaryGlobalValue { opcode: Opcode::SymbolValue, global_value } => {
                    let GlobalValueData::Symbol { name: ExternalName::User(name), .. } =
                        func.global_values[global_value]
                    else {
                        panic!("the tests' runner reads only the tables a pass wrote");
                    };
                    let table = tables.iter().position(|table| table.name == name).unwrap();
                    run.address(table)
                }
                InstructionData::Load { opcode, arg, offset, .. } => {
                    let count_bytes = match opcode {
                        Opcode::Uload8 => 1,
                        Opcode::Uload16 => 2,
                        Opcode::Uload32 => 4,
                        _ => u64::from(ty.unwrap().bytes()),
                    };
                    run.read(run.get(arg).wrapping_add_signed(i64::from(offset)), count_bytes)
                }
                InstructionData::Jump { destination, .. } => {
                    block = run.enter(destination);
                    break;
                }
                InstructionData::Brif { arg, blocks: [then, otherwise], .. } => {
                    block = match run.get(arg) {
                        0 => run.enter(otherwise),
                        _ => run.enter(then),
                    };
                    break;
                }
                InstructionData::BranchTable { arg, table, .. } => {
                    let table = &func.dfg.jump_tables[table];
                    let row = table.as_slice().get(run.get(arg) as usize).copied();
                    block = run.enter(row.unwrap_or(table.default_block()));
                    break;
                }
                InstructionData::MultiAry { opcode: Opcode::Return, args } => {
                    let returned = args.as_slice(&func.dfg.value_lists).iter().map(|&value| run.get(value));
                    return Ended::Returned(returned.collect());
                }
                InstructionData::Trap { .. } => return Ended::Trapped,
                ref other => panic!("the tests' runner has no `{}`", other.opcode()),
            };
            run.set(result.unwrap(), bits);
        }
    }
    panic!("the function did not end within {MOST_BRANCHES} branches");
}
