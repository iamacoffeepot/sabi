//! Lookup tables: a switch whose arms only give numbers to the block where they meet becomes a lookup of each
//! number by the switch's key.
//!
//! A `match` that maps one small set of numbers to another (a byte to its class in a lexer, an enum to a string
//! length, a state to the next) reaches this program as a `br_table` or a ladder of tests (`switch.rs`), with an
//! arm for each key that holds a constant and jumps to the block where the arms meet. The branch is an indirect
//! jump an engine's predictor has to guess, and the arms are code. This pass reads what each key gives each
//! parameter of that block (`../arms.rs`) and, when every key gives constants, writes each parameter as one
//! *column* with a row a key (`column.rs`): computed from the key, shifted out of a constant word, or loaded from
//! a table of read-only bytes. The branch becomes a jump to the block where the arms met, and the arms are left
//! for the removal of blocks nothing enters.
//!
//! **A value with no row.** A `br_table` sends an index past its last entry to its default destination, and a
//! ladder every value it does not test. Unless the key cannot be such a value (`thread::greatest`), the lookup
//! stands behind one test of the row against the number of rows, whose other side is the old default destination
//! exactly as it was. Nothing is assumed of that destination: it may trap, and still does.
//!
//! **Rows Rust marks unreachable.** A destination that is only `trap user1` is MIR's `Unreachable`: reaching it
//! is undefined behaviour, and the lowering already leaves such branches out (`lower_unreachable_edges`). Under
//! the same switch, a row that leads there holds anything, and a default that leads there needs no test. With the
//! switch off, such a row is a destination that gives no constants, and the switch is left as it is.
//!
//! **What is left alone.** A switch with an arm that does anything but pass constants on, arms that meet in
//! different blocks, more than [`MOST_COLUMNS`] columns or [`switch::MOST_ROWS`] rows, and a block parameter
//! that is given a constant by one arm and another value by another.
//!
//! **What a lookup may cost.** A lookup has no indirect jump and less code than the arms, but it is not always
//! fewer instructions: a test of the row and a shifted word are more WebAssembly instructions than a `br_table`
//! and the constant of one arm. A switch is replaced only when the lookup runs at most [`Limits::extra`] more
//! instructions than the branch did, by the count of `cost.rs`.
//!
//! **Tables.** A column of read-only bytes is noted in [`Table`] under a name of the body's own
//! ([`TABLE_NAMESPACE`]); `function.rs` defines the bytes as data of the object once the body is through the
//! steps, one object for all bodies that read the same bytes, and gives the name its data id.
//!
//! The shape of the pass, a row a key and a column a value with the default behind one test of the row, and its
//! limits ([`MOST_COLUMNS`], [`switch::MOST_ROWS`], [`MOST_WHOLE_BYTES`]) follow Rattle's `columns` pass
//! (`compiler/backend/codegen/optimizing/passes/columns`, Apache-2.0, Copyright 2026 Anthropic PBC).

mod column;
mod cost;
mod switch;
#[cfg(test)]
mod tests;

use super::arms::{self, Given, Outcome, Uses};
use super::thread;
use column::Column;
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    Block, BlockArg, BlockCall, ExternalName, Function, GlobalValueData, InstBuilder, InstructionData, MemFlagsData,
    Opcode, Type, UserExternalName, UserExternalNameRef, Value, types,
};
use switch::Switch;

/// The namespace of the names a body gives its tables until the object defines them: neither a function's (0)
/// nor a data object's (1).
pub(super) const TABLE_NAMESPACE: u32 = 2;

/// The most parameters of the block where the arms meet that are looked up.
const MOST_COLUMNS: usize = 4;

/// The most bytes of rows added so that every value of the key has one and no test is left.
const MOST_WHOLE_BYTES: usize = 512;

/// The parts of the pass a unit can turn off.
#[derive(Debug, Clone, Copy)]
pub(super) struct Parts {
    /// A destination Rust marks unreachable is a row that holds anything, and as a default needs no test.
    pub(super) unreachable: bool,
}

/// The numbers the pass decides by.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// The most WebAssembly instructions a lookup may run above the branch it replaces ([`cost`]).
    pub(super) extra: usize,
}

/// Read-only bytes a body loads from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Table {
    /// The name the body's `symbol_value` reads the table's address by.
    pub(super) name: UserExternalNameRef,
    pub(super) bytes: Vec<u8>,
    pub(super) align_bytes: u8,
}

/// What the pass did to one function.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Looked {
    /// Switches replaced by lookups, or by a jump when every arm gave the same.
    pub(super) switches: usize,
    /// Columns written, of every kind.
    pub(super) columns: usize,
}

/// What one parameter of the block where the arms meet is given.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Lane {
    /// The same by every arm.
    Passed(Given),
    /// A constant of the type by each arm, looked up by the row.
    Column(Column, Type),
}

/// A switch as it is to be written.
#[derive(Debug)]
struct Plan {
    join: Block,
    lanes: Vec<Lane>,
    /// How many rows the columns have.
    rows: usize,
    /// Whether a value with no row can arrive, and must be sent where the switch sent it.
    tests_range: bool,
}

/// What one row of a switch leads to.
#[derive(Debug, Clone)]
enum Row {
    /// Nothing that may run: the row holds anything.
    Free,
    Gives(Outcome),
}

/// Replaces every switch of the function whose arms only give constants by lookups. Tables of read-only bytes
/// are added to `tables`. The arms nothing enters any more are left in the layout.
pub(super) fn look_up(
    func: &mut Function,
    pointer_type: Type,
    parts: Parts,
    limits: Limits,
    tables: &mut Vec<Table>,
) -> Looked {
    let mut looked = Looked::default();
    // Most blocks end in no switch, and most functions hold none: they cost only this look.
    let blocks: Vec<Block> = func.layout.blocks().filter(|&block| switch::begins(func, block)).collect();
    if blocks.is_empty() {
        return looked;
    }

    let mut uses = Uses::of(func);
    let mut entries = entries(func);
    for block in blocks {
        // A rung only the ladder above it entered is a ladder nothing runs once that one is a lookup.
        if entries[block] == 0 {
            continue;
        }
        let Some(switch) = switch::read(func, &uses, block) else {
            continue;
        };
        let Some(plan) = plan(func, &uses, &switch, parts) else {
            continue;
        };
        let (branch, lookup) = cost::of(&switch, &plan);
        if lookup > branch + limits.extra {
            continue;
        }
        looked.switches += 1;
        looked.columns += plan.lanes.iter().filter(|lane| matches!(lane, Lane::Column(..))).count();
        write(func, block, &switch, &plan, pointer_type, tables);
        // The lookup's block no longer enters the first rung; a rung nothing enters no longer enters the next.
        for &rung in &switch.rungs {
            entries[rung] = entries[rung].saturating_sub(1);
            if entries[rung] != 0 {
                break;
            }
        }
        // The lookup reads values the arms did, and the arms may be blocks a later switch would pass by.
        uses = Uses::of(func);
        remove_unread(func, &uses, &switch.tests);
    }
    looked
}

/// How many branch destinations name each block. The entry block, which nothing names, counts as entered once.
fn entries(func: &Function) -> SecondaryMap<Block, u32> {
    let mut entries: SecondaryMap<Block, u32> = SecondaryMap::new();
    entries.resize(func.dfg.num_blocks());
    if let Some(entry) = func.layout.entry_block() {
        entries[entry] = 1;
    }
    for block in func.layout.blocks() {
        let Some(last) = func.layout.last_inst(block) else {
            continue;
        };
        let calls = func.dfg.insts[last].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
        for call in calls {
            entries[call.block(&func.dfg.value_lists)] += 1;
        }
    }
    entries
}

/// What each row of the switch leads to, or `None` when one leads to a block that does more than pass constants
/// on, or a key between a ladder's keys goes somewhere that does.
fn rows(func: &Function, uses: &Uses, switch: &Switch, otherwise: &Row, parts: Parts) -> Option<Vec<Row>> {
    let row = |call: &Option<BlockCall>| match call {
        Some(call) => led_to(func, uses, *call, parts.unreachable),
        None => Some(otherwise.clone()),
    };
    switch.rows.iter().map(row).collect()
}

/// What a destination leads to. With `unreachable`, a block Rust marks unreachable is a free row.
fn led_to(func: &Function, uses: &Uses, call: BlockCall, unreachable: bool) -> Option<Row> {
    let block = call.block(&func.dfg.value_lists);
    if unreachable && arms::is_unreachable(func, block) {
        return Some(Row::Free);
    }
    arms::outcome(func, uses, call).map(Row::Gives)
}

/// What the rows give one parameter of the block where they meet.
fn lane(rows: &[Row], place: usize) -> Option<Lane> {
    let given: Vec<Option<Given>> = rows
        .iter()
        .map(|row| match row {
            Row::Free => None,
            Row::Gives(outcome) => Some(outcome.given[place]),
        })
        .collect();
    let first = given.iter().flatten().next().copied()?;
    let all_the_same = given.iter().flatten().all(|&one| one == first);
    if all_the_same {
        return Some(Lane::Passed(first));
    }

    let Given::Constant { ty, .. } = first else {
        return None;
    };
    let constant = |one: &Option<Given>| match *one {
        None => Some(None),
        Some(Given::Constant { bits, ty: of }) if of == ty => Some(Some(bits)),
        Some(_) => None,
    };
    let numbers: Vec<Option<u64>> = given.iter().map(constant).collect::<Option<_>>()?;
    Some(Lane::Column(column::of(&numbers, ty), ty))
}

/// One lane for each parameter of the block where the rows meet, when the rows meet in one block and no more than
/// [`MOST_COLUMNS`] parameters are looked up.
fn lanes(func: &Function, rows: &[Row]) -> Option<(Block, Vec<Lane>)> {
    let mut outcomes = rows.iter().filter_map(|row| match row {
        Row::Free => None,
        Row::Gives(outcome) => Some(outcome),
    });
    let join = outcomes.next()?.join;
    let parameters = func.dfg.block_params(join).len();
    let meet = |row: &Row| match row {
        Row::Free => true,
        Row::Gives(outcome) => outcome.join == join && outcome.given.len() == parameters,
    };
    if !rows.iter().all(meet) {
        return None;
    }

    let lanes: Vec<Lane> = (0..parameters).map(|place| lane(rows, place)).collect::<Option<_>>()?;
    let columns = lanes.iter().filter(|lane| matches!(lane, Lane::Column(..))).count();
    (columns <= MOST_COLUMNS).then_some((join, lanes))
}

/// About how many bytes of table one more row takes: a byte for a column that reads no memory, as Rattle counts.
fn row_bytes(lanes: &[Lane]) -> usize {
    let bytes = lanes.iter().map(|lane| match lane {
        Lane::Passed(_) => 0,
        Lane::Column(Column::Table { entry_bytes, .. }, _) => *entry_bytes as usize,
        Lane::Column(..) => 1,
    });
    bytes.sum::<usize>().max(1)
}

fn plan(func: &Function, uses: &Uses, switch: &Switch, parts: Parts) -> Option<Plan> {
    let otherwise = led_to(func, uses, switch.otherwise, parts.unreachable);
    // A key between a ladder's keys goes where every other value does, which must then give constants too.
    let between = otherwise.clone().unwrap_or(Row::Free);
    let has_keys_between = switch.rows.iter().any(Option::is_none);
    if has_keys_between && otherwise.is_none() {
        return None;
    }
    let mut rows = rows(func, uses, switch, &between, parts)?;
    let (join, mut lanes) = lanes(func, &rows)?;

    let free_otherwise = matches!(otherwise, Some(Row::Free));
    // The greatest row a key can ask for, when the keys start at zero: a ladder's rows start at its least key,
    // and a value below it wraps to a row past the last.
    let greatest = thread::greatest(func, switch.on).filter(|_| switch.first_key == 0);
    let always_has_a_row = greatest.is_some_and(|greatest| greatest < rows.len() as u64);
    // A default that gives what every row gives needs no test either: the switch decides nothing.
    let decides_nothing = match &otherwise {
        Some(Row::Gives(outcome)) => {
            let same = |(lane, given): (&Lane, &Given)| matches!(lane, Lane::Passed(passed) if passed == given);
            outcome.join == join && lanes.iter().zip(&outcome.given).all(same)
        }
        _ => false,
    };
    let mut tests_range = !free_otherwise && !always_has_a_row && !decides_nothing;

    if let (true, Some(Row::Gives(outcome)), Some(greatest)) = (tests_range, &otherwise, greatest) {
        // With a row for every value the key can have, the default is rows like any other and no test is left.
        let all_rows = usize::try_from(greatest).ok().and_then(|greatest| greatest.checked_add(1));
        let small = all_rows.filter(|&all| all <= switch::MOST_ROWS && all * row_bytes(&lanes) <= MOST_WHOLE_BYTES);
        if let Some(all_rows) = small {
            let mut whole = rows.clone();
            whole.resize(all_rows, Row::Gives(outcome.clone()));
            let with_every_row = self::lanes(func, &whole).filter(|(whole_join, _)| *whole_join == join);
            if let Some((_, whole_lanes)) = with_every_row {
                rows = whole;
                lanes = whole_lanes;
                tests_range = false;
            }
        }
    }
    Some(Plan { join, lanes, rows: rows.len(), tests_range })
}

/// Writes the lookups of `plan` in place of the switch that ends `block`.
fn write(func: &mut Function, block: Block, switch: &Switch, plan: &Plan, pointer_type: Type, tables: &mut Vec<Table>) {
    let last = func.layout.last_inst(block).expect("a block with a switch has a last instruction");
    let location = func.srcloc(last);
    let cold = func.layout.is_cold(block);
    let otherwise = copied(func, switch.otherwise);

    let looks_up = plan.lanes.iter().any(|lane| matches!(lane, Lane::Column(..)));
    let mut cursor = FuncCursor::new(func).at_inst(last).with_srcloc(location);
    // The row: the key less the least key, in a type of at least 32 bits so that the number of rows fits it.
    // A switch that decides nothing reads no row.
    let mut row = switch.on;
    let mut row_type = cursor.func.dfg.value_type(row);
    if plan.tests_range || looks_up {
        if row_type.bits() < types::I32.bits() {
            row = cursor.ins().uextend(types::I32, row);
            row_type = types::I32;
        }
        if switch.first_key != 0 {
            let first_key = constant(&mut cursor, row_type, switch.first_key);
            row = cursor.ins().isub(row, first_key);
        }
    }

    // With nothing to look up, the test's own branch gives the block where the arms met what they all gave.
    let looked = match plan.tests_range && looks_up {
        false => None,
        true => {
            let looked = cursor.func.dfg.make_block();
            cursor.func.layout.insert_block_after(looked, block);
            if cold {
                cursor.func.layout.set_cold(looked);
            }
            Some(looked)
        }
    };
    let has_a_row = plan.tests_range.then(|| {
        let rows = constant(&mut cursor, row_type, plan.rows as u64);
        cursor.ins().icmp(IntCC::UnsignedLessThan, row, rows)
    });
    if let Some(looked) = looked {
        cursor.goto_bottom(looked);
    }
    if looks_up && row_type.bits() > types::I32.bits() {
        row = cursor.ins().ireduce(types::I32, row);
    }

    let mut given: Vec<BlockArg> = Vec::with_capacity(plan.lanes.len());
    for lane in &plan.lanes {
        let value = match lane {
            Lane::Passed(Given::Value(value)) => *value,
            Lane::Passed(Given::Constant { bits, ty }) => constant(&mut cursor, *ty, *bits),
            Lane::Column(column, ty) => looked_up(&mut cursor, row, column, *ty, pointer_type, tables),
        };
        given.push(BlockArg::Value(value));
    }
    let to_join = cursor.func.dfg.block_call(plan.join, &given);
    let ends_looked = InstructionData::Jump { opcode: Opcode::Jump, destination: to_join };
    cursor.func.dfg.insts[last] = match (has_a_row, looked) {
        (None, _) => ends_looked,
        (Some(has_a_row), None) => {
            InstructionData::Brif { opcode: Opcode::Brif, arg: has_a_row, blocks: [to_join, otherwise] }
        }
        (Some(has_a_row), Some(looked)) => {
            let jump = cursor.func.dfg.make_inst(ends_looked);
            cursor.func.layout.append_inst(jump, looked);
            cursor.func.set_srcloc(jump, location);
            let to_looked = cursor.func.dfg.block_call(looked, &[]);
            InstructionData::Brif { opcode: Opcode::Brif, arg: has_a_row, blocks: [to_looked, otherwise] }
        }
    };
}

/// An integer constant of the type, written at the cursor. `bits` has no bit set above the type's width.
fn constant(cursor: &mut FuncCursor<'_>, ty: Type, bits: u64) -> Value {
    cursor.ins().iconst(ty, (bits & arms::mask(ty)).cast_signed())
}

/// The value as an integer of another width: its low bits, or itself with zeros above.
fn resized(cursor: &mut FuncCursor<'_>, value: Value, to: Type) -> Value {
    let from = cursor.func.dfg.value_type(value);
    match from.bits().cmp(&to.bits()) {
        std::cmp::Ordering::Less => cursor.ins().uextend(to, value),
        std::cmp::Ordering::Equal => value,
        std::cmp::Ordering::Greater => cursor.ins().ireduce(to, value),
    }
}

/// The value shifted left by the binary logarithm of `scale`, a power of two.
fn scaled(cursor: &mut FuncCursor<'_>, value: Value, scale: u32) -> Value {
    if scale == 1 {
        return value;
    }
    let ty = cursor.func.dfg.value_type(value);
    let shift = constant(cursor, ty, u64::from(scale.trailing_zeros()));
    cursor.ins().ishl(value, shift)
}

/// Writes the lookup of the column's row `row`, a 32-bit value below the number of rows, as a value of `ty`.
fn looked_up(
    cursor: &mut FuncCursor<'_>,
    row: Value,
    column: &Column,
    ty: Type,
    pointer_type: Type,
    tables: &mut Vec<Table>,
) -> Value {
    match column {
        Column::Line { first, step } => {
            // Narrower arithmetic would be masked at every step by the lowering: the low bits are the same.
            let wide = if ty.bits() > types::I32.bits() {
                types::I64
            } else {
                types::I32
            };
            let mut value = resized(cursor, row, wide);
            if *step != 1 {
                let step = constant(cursor, wide, *step);
                value = cursor.ins().imul(value, step);
            }
            if *first != 0 {
                let first = constant(cursor, wide, *first);
                value = cursor.ins().iadd(value, first);
            }
            resized(cursor, value, ty)
        }
        Column::Word { word, word_type, field_bits } => {
            let row = resized(cursor, row, *word_type);
            let shift = scaled(cursor, row, *field_bits);
            let word = constant(cursor, *word_type, *word);
            let shifted = cursor.ins().ushr(word, shift);
            let field = constant(cursor, *word_type, u64::MAX >> (u64::BITS - field_bits));
            let value = cursor.ins().band(shifted, field);
            resized(cursor, value, ty)
        }
        Column::Table { bytes, entry_bytes } => {
            let name = table(cursor.func, tables, bytes, *entry_bytes);
            let symbol = cursor.func.create_global_value(GlobalValueData::Symbol {
                name: ExternalName::user(name),
                offset: 0.into(),
                colocated: true,
                tls: false,
            });
            let base = cursor.ins().symbol_value(pointer_type, symbol);
            let row = resized(cursor, row, pointer_type);
            let offset = scaled(cursor, row, *entry_bytes);
            let address = cursor.ins().iadd(base, offset);
            // No flag says the load cannot trap: nothing may then move it in front of the test of its row.
            let flags = MemFlagsData::new();
            match (*entry_bytes, ty.bytes()) {
                (entry, whole) if entry == whole => cursor.ins().load(ty, flags, address, 0),
                (1, _) => cursor.ins().uload8(ty, flags, address, 0),
                (2, _) => cursor.ins().uload16(ty, flags, address, 0),
                _ => cursor.ins().uload32(flags, address, 0),
            }
        }
    }
}

/// The name of the body's table of these bytes: the one it has already, or a new one.
fn table(func: &mut Function, tables: &mut Vec<Table>, bytes: &[u8], entry_bytes: u32) -> UserExternalNameRef {
    let align_bytes = entry_bytes as u8;
    let same = |table: &&Table| table.bytes == bytes && table.align_bytes == align_bytes;
    if let Some(table) = tables.iter().find(same) {
        return table.name;
    }
    let index = u32::try_from(tables.len()).expect("a body has fewer tables than instructions");
    let name = func.declare_imported_user_function(UserExternalName::new(TABLE_NAMESPACE, index));
    tables.push(Table { name, bytes: bytes.to_vec(), align_bytes });
    name
}

/// A new block call to the same block with the same arguments, so that no value list is shared with the jump
/// table it came from.
fn copied(func: &mut Function, call: BlockCall) -> BlockCall {
    let block = call.block(&func.dfg.value_lists);
    let arguments: Vec<BlockArg> = call.args(&func.dfg.value_lists).collect();
    func.dfg.block_call(block, &arguments)
}

/// Takes out the instructions of a ladder's first test that nothing reads any more: the compare, then its
/// constant.
fn remove_unread(func: &mut Function, uses: &Uses, tests: &[Value]) {
    for &test in tests {
        if uses.of_value(func, test) != 0 {
            continue;
        }
        let Some(compare) = func.dfg.value_def(test).inst() else {
            continue;
        };
        let operands: Vec<Value> = func.dfg.inst_args(compare).to_vec();
        func.layout.remove_inst(compare);
        for operand in operands {
            let only_read_there = uses.of_value(func, operand) == 1 && arms::constant(func, operand).is_some();
            let constant = func.dfg.value_def(func.dfg.resolve_aliases(operand)).inst();
            if let (true, Some(constant)) = (only_read_there, constant) {
                func.layout.remove_inst(constant);
            }
        }
    }
}
