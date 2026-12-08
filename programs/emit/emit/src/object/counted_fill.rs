//! Counted fills: a fill put before a loop that stores one unchanging value a turn at consecutive addresses.
//!
//! `Vec::resize` and its kin leave a loop of this form once their helpers are in the body:
//!
//! ```text
//! header(p, i, len):  brif (icmp ult i, n), turn, after
//! turn:               store v, p
//!                     jump header(p + 4, i + 1, len + 1)
//! ```
//!
//! `loop_idiom.rs` makes a fill of a loop only when the pointer is its counter, the value a constant and no loop
//! value is read after it. Here the counter is any parameter that steps by one, the value may be one the body
//! does not know, the address is a parameter that steps by the store's width or a fixed base plus a scaled
//! parameter, and the other parameters step by any constants.
//!
//! The loop is left as it is. Every edge that entered it goes to a new block instead, which works out the turns
//! the loop is about to make. When they are at least [`Limits::turns`] and the value is one byte repeated, a
//! second new block calls `memset` for those turns and enters the loop with every parameter as that many turns
//! would have left it, so that the loop's own test leaves at once. Otherwise the first block enters the loop with
//! the parameters it was given. Every value read after the loop is therefore still the loop's own, and a loop of
//! few turns pays the tests and no call: a fill is a call into the host, dearer than a few stores.
//!
//! What makes the fill the same as the turns it replaces: the loop's blocks hold one store and otherwise only
//! instructions with no effect, so nothing reads memory between two turns; the store cannot trap; and the bytes
//! one turn writes are those `memset` writes, which the value's test establishes. The turns handed to one call are
//! capped so that their bytes are a number the address type holds; the loop then makes the rest itself.

use super::loop_idiom::{const_int, is_pure_instruction, match_icmp, splatted_byte};
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::condcodes::{CondCode, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, Endianness, ExtFuncData, ExternalName, Function, Inst, InstBuilder, InstructionData,
    Opcode, Signature, Type, Value, ValueDef, types,
};

/// The most blocks one turn of a loop taken here has after its header.
const TURN_BLOCKS: usize = 16;

/// The numbers the unit sets.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// The fewest turns a fill is called for; a loop about to make fewer runs as it is.
    pub(super) turns: usize,
}

/// How the loop's test reads its counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Test {
    /// A turn is made while the counter is below the bound, unsigned.
    Below,
    /// A turn is made while the counter differs from the bound.
    Differs,
}

/// A value that is the same on every turn.
#[derive(Debug, Clone, Copy)]
enum Fixed {
    /// Defined outside the loop's blocks, and so above every edge that enters the loop.
    Outside(Value),
    /// A constant, wherever it is defined.
    Constant(i64),
}

/// What a turn stores.
#[derive(Debug, Clone, Copy)]
enum Stored {
    /// A constant that is this byte repeated.
    Byte(u8),
    /// A value the body does not know: whether it is one byte repeated is tested before the loop.
    Unknown(Value),
}

/// Where a turn stores.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// At the header parameter of this index, which steps by the store's width.
    Pointer(usize),
    /// At a fixed base plus the header parameter of this index, which steps by one, shifted left by `shift`.
    Indexed { base: Fixed, index: usize, shift: u32 },
}

/// What is known of the turns a loop makes each time it is entered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turns {
    /// This many, at least one: the bound is a constant and every entry passes the counter one same constant.
    Known(u64),
    /// Counted where the loop is entered.
    Counted,
}

/// The most bytes of a fill of constant length that the lowering writes as stores where it stands.
const STORED_BYTES: u64 = 16;

/// One loop the pass takes.
#[derive(Debug)]
pub(super) struct Loop {
    header: Block,
    /// The branch instructions that enter the loop from outside it.
    entries: Vec<Inst>,
    turns: Turns,
    /// The index of the header parameter the loop's test reads; it steps by one.
    counter: usize,
    bound: Fixed,
    test: Test,
    /// What each header parameter gains a turn; zero for one passed on unchanged.
    steps: Vec<i64>,
    /// The bytes one turn stores: 1, 2, 4 or 8.
    width: u32,
    stored: Stored,
    place: Place,
    /// The store's own offset from its address.
    offset: i32,
}

/// The loops of `func` that store one unchanging value a turn at consecutive addresses, in layout order. `cfg` is
/// the body's as it is given.
pub(super) fn find(func: &Function, cfg: &ControlFlowGraph, pointer_type: Type, limits: Limits) -> Vec<Loop> {
    let headers = func.layout.blocks().filter(|&block| !func.dfg.block_params(block).is_empty());
    headers.filter_map(|header| match_loop(func, cfg, header, pointer_type, limits)).collect()
}

/// Puts a fill before each loop [`find`] gave. A loop written leaves the graph stale; the loops found before it
/// stay as they were read, because the new blocks branch only to that loop's header and its entries keep every
/// other destination.
pub(super) fn write(
    func: &mut Function,
    found: &[Loop],
    pointer_type: Type,
    memset_name: &ExternalName,
    limits: Limits,
) {
    for one in found {
        write_fill(func, one, pointer_type, memset_name, limits);
    }
}

fn match_loop(
    func: &Function,
    cfg: &ControlFlowGraph,
    header: Block,
    pointer_type: Type,
    limits: Limits,
) -> Option<Loop> {
    let last = func.layout.last_inst(header)?;
    let InstructionData::Brif { arg, blocks, .. } = func.dfg.insts[last] else {
        return None;
    };
    let (code, left, right) = match_icmp(func, func.dfg.resolve_aliases(arg))?;
    let arms = blocks.map(|call| call.block(&func.dfg.value_lists));
    if arms[0] == arms[1] {
        return None;
    }

    let (turn, code) = match turn_blocks(func, cfg, header, arms[0]) {
        Some(turn) => (turn, code),
        None => (turn_blocks(func, cfg, header, arms[1])?, code.complement()),
    };
    let latch = *turn.last()?;
    let mut inside = turn.clone();
    inside.push(header);

    let params = func.dfg.block_params(header);
    let passed = passed_back(func, latch)?;
    let steps: Vec<i64> =
        params.iter().zip(&passed).map(|(&param, &back)| step_of(func, param, back)).collect::<Option<_>>()?;
    let all_passed = passed.len() == params.len();
    let steppers_are_addresses =
        params.iter().zip(&steps).all(|(&param, &step)| step == 0 || func.dfg.value_type(param) == pointer_type);
    if !all_passed || !steppers_are_addresses {
        return None;
    }

    let index_of = |value: Value| params.iter().position(|&param| param == value);
    let (code, counter, bound) = match (index_of(left), index_of(right)) {
        (Some(counter), None) => (code, counter, right),
        (None, Some(counter)) => (code.swap_args(), counter, left),
        _ => return None,
    };
    let test = match code {
        IntCC::UnsignedLessThan => Test::Below,
        IntCC::NotEqual => Test::Differs,
        _ => return None,
    };
    let counts_up = steps[counter] == 1;
    let counter_is_address = func.dfg.value_type(params[counter]) == pointer_type;
    if !counts_up || !counter_is_address {
        return None;
    }
    let bound = fixed(func, &inside, bound)?;

    let header_is_pure = func.layout.block_insts(header).all(|inst| inst == last || is_pure_instruction(func, inst));
    if !header_is_pure {
        return None;
    }
    let store = only_store(func, &turn)?;
    let InstructionData::Store { opcode: Opcode::Store, args, flags, offset } = func.dfg.insts[store] else {
        return None;
    };
    let flags = func.dfg.mem_flags[flags];
    let never_traps = flags.notrap();
    let little_endian = flags.explicit_endianness() != Some(Endianness::Big);
    let [value, address] = args.map(|arg| func.dfg.resolve_aliases(arg));
    let value_type = func.dfg.value_type(value);
    let width = value_type.bytes();
    let is_whole_bytes = value_type.is_int() && matches!(width, 1 | 2 | 4 | 8);
    if !never_traps || !little_endian || !is_whole_bytes {
        return None;
    }

    let stored = match fixed(func, &inside, value)? {
        Fixed::Constant(number) => Stored::Byte(splatted_byte(number, width)?),
        Fixed::Outside(value) => Stored::Unknown(value),
    };
    let place = place_of(func, &inside, params, &steps, address, width)?;
    let entries: Vec<Inst> =
        cfg.pred_iter(header).filter(|entry| entry.block != latch).map(|entry| entry.inst).collect();

    let turns = match known_turns(func, header, &entries, counter, bound, test, pointer_type) {
        Some(count) => {
            let bytes = count.checked_mul(u64::from(width))?;
            let is_stores = bytes <= STORED_BYTES;
            let is_long = count >= limits.turns as u64;
            let fits = bytes <= largest(pointer_type);
            let worth_a_fill = count > 0 && fits && (is_stores || is_long);
            if !worth_a_fill {
                return None;
            }
            Turns::Known(count)
        }
        None => Turns::Counted,
    };
    Some(Loop { header, entries, turns, counter, bound, test, steps, width, stored, place, offset: offset.into() })
}

/// The turns the loop makes whenever it is entered, when the bound is a constant and every entry passes the
/// counter one same constant.
fn known_turns(
    func: &Function,
    header: Block,
    entries: &[Inst],
    counter: usize,
    bound: Fixed,
    test: Test,
    pointer_type: Type,
) -> Option<u64> {
    let Fixed::Constant(bound) = bound else {
        return None;
    };
    let mut starts = Vec::new();
    for &inst in entries {
        for call in func.dfg.insts[inst].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables) {
            if call.block(&func.dfg.value_lists) != header {
                continue;
            }
            let BlockArg::Value(passed) = call.args(&func.dfg.value_lists).nth(counter)? else {
                return None;
            };
            starts.push(constant(func, func.dfg.resolve_aliases(passed))?);
        }
    }
    let start = *starts.first()?;
    let all_same = starts.iter().all(|&other| other == start);
    if !all_same {
        return None;
    }

    let mask = largest(pointer_type);
    let (bound, start) = (bound as u64 & mask, start as u64 & mask);
    let turns = match test {
        Test::Below => bound.saturating_sub(start),
        Test::Differs => bound.wrapping_sub(start) & mask,
    };
    Some(turns)
}

/// The blocks of one turn, from the header's arm `first` to the block that jumps back to the header, when they
/// are one path: each is entered from the block before it alone, takes no parameter and ends in a plain jump.
fn turn_blocks(func: &Function, cfg: &ControlFlowGraph, header: Block, first: Block) -> Option<Vec<Block>> {
    let mut turn = Vec::new();
    let mut block = first;

    while turn.len() < TURN_BLOCKS {
        let is_header = block == header;
        let entered_once = cfg.pred_iter(block).nth(1).is_none();
        let takes_nothing = func.dfg.block_params(block).is_empty();
        if is_header || !entered_once || !takes_nothing {
            return None;
        }
        turn.push(block);

        let last = func.layout.last_inst(block)?;
        let InstructionData::Jump { destination, .. } = func.dfg.insts[last] else {
            return None;
        };
        block = destination.block(&func.dfg.value_lists);
        if block == header {
            return Some(turn);
        }
    }
    None
}

/// What the block that ends a turn passes back to the header.
fn passed_back(func: &Function, latch: Block) -> Option<Vec<Value>> {
    let last = func.layout.last_inst(latch)?;
    let InstructionData::Jump { destination, .. } = func.dfg.insts[last] else {
        return None;
    };
    let values = destination.args(&func.dfg.value_lists).map(|passed| match passed {
        BlockArg::Value(value) => Some(func.dfg.resolve_aliases(value)),
        _ => None,
    });
    values.collect()
}

/// What `parameter` gains when `back` is passed for it: zero when it is passed on, a constant when `back` is the
/// parameter plus one.
fn step_of(func: &Function, parameter: Value, back: Value) -> Option<i64> {
    if back == parameter {
        return Some(0);
    }
    let ValueDef::Result(inst, 0) = func.dfg.value_def(back) else {
        return None;
    };
    let InstructionData::Binary { opcode: Opcode::Iadd, args } = func.dfg.insts[inst] else {
        return None;
    };
    let [left, right] = args.map(|arg| func.dfg.resolve_aliases(arg));
    if left == parameter {
        return constant(func, right);
    }
    if right == parameter {
        return constant(func, left);
    }
    None
}

/// The constant `value` is, as a signed number of its own width.
fn constant(func: &Function, value: Value) -> Option<i64> {
    let bits = func.dfg.value_type(value).bits();
    let spare = 64_u32.checked_sub(bits)?;
    const_int(func, value).map(|number| (number << spare) >> spare)
}

fn fixed(func: &Function, inside: &[Block], value: Value) -> Option<Fixed> {
    if let Some(number) = constant(func, value) {
        return Some(Fixed::Constant(number));
    }
    let home = match func.dfg.value_def(value) {
        ValueDef::Result(inst, _) => func.layout.inst_block(inst)?,
        ValueDef::Param(block, _) => block,
        ValueDef::Union(..) => return None,
    };
    let outside = !inside.contains(&home);
    outside.then_some(Fixed::Outside(value))
}

/// The one store of a turn, when every other instruction of the turn's blocks but their jumps has no effect.
fn only_store(func: &Function, turn: &[Block]) -> Option<Inst> {
    let mut store = None;

    for &block in turn {
        let last = func.layout.last_inst(block)?;
        for inst in func.layout.block_insts(block) {
            let is_jump = inst == last;
            let has_no_effect = is_pure_instruction(func, inst);
            if is_jump || has_no_effect {
                continue;
            }
            let is_second = store.is_some();
            if is_second {
                return None;
            }
            store = Some(inst);
        }
    }
    store
}

fn place_of(
    func: &Function,
    inside: &[Block],
    params: &[Value],
    steps: &[i64],
    address: Value,
    width: u32,
) -> Option<Place> {
    if let Some(index) = params.iter().position(|&param| param == address) {
        let strides = steps[index] == i64::from(width);
        return strides.then_some(Place::Pointer(index));
    }

    let ValueDef::Result(inst, 0) = func.dfg.value_def(address) else {
        return None;
    };
    let InstructionData::Binary { opcode: Opcode::Iadd, args } = func.dfg.insts[inst] else {
        return None;
    };
    let [left, right] = args.map(|arg| func.dfg.resolve_aliases(arg));
    let (base, index) = match (scaled(func, params, steps, left, width), scaled(func, params, steps, right, width)) {
        (None, Some(index)) => (left, index),
        (Some(index), None) => (right, index),
        _ => return None,
    };
    let base = fixed(func, inside, base)?;
    Some(Place::Indexed { base, index, shift: width.trailing_zeros() })
}

/// The index of the header parameter that steps by one and that `value` is `width` times.
fn scaled(func: &Function, params: &[Value], steps: &[i64], value: Value, width: u32) -> Option<usize> {
    let counting = |value: Value| params.iter().position(|&param| param == value).filter(|&index| steps[index] == 1);
    if width == 1 {
        return counting(value);
    }

    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return None;
    };
    let InstructionData::Binary { opcode, args } = func.dfg.insts[inst] else {
        return None;
    };
    let [scaled, amount] = args.map(|arg| func.dfg.resolve_aliases(arg));
    let amount = constant(func, amount)?;
    let times = match opcode {
        Opcode::Ishl if (0..4).contains(&amount) => 1 << amount,
        Opcode::Imul => amount,
        _ => return None,
    };
    let is_width = times == i64::from(width);
    is_width.then(|| counting(scaled)).flatten()
}

fn write_fill(func: &mut Function, found: &Loop, pointer_type: Type, memset_name: &ExternalName, limits: Limits) {
    let header = found.header;
    let before = new_block_before(func, header);
    for &inst in &found.entries {
        let dfg = &mut func.dfg;
        let calls = dfg.insts[inst].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables);
        for call in calls {
            if call.block(&dfg.value_lists) == header {
                call.set_block(before, &mut dfg.value_lists);
            }
        }
    }

    let mut signature = Signature::new(func.signature.call_conv);
    signature.params.push(AbiParam::new(pointer_type));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(pointer_type));
    signature.returns.push(AbiParam::new(pointer_type));
    let signature = func.import_signature(signature);
    let memset =
        func.import_function(ExtFuncData { name: memset_name.clone(), signature, colocated: false, patchable: false });

    let kinds: Vec<Type> = func.dfg.block_params(header).iter().map(|&param| func.dfg.value_type(param)).collect();
    let starts: Vec<Value> = kinds.into_iter().map(|kind| func.dfg.append_block_param(before, kind)).collect();
    let untouched: Vec<BlockArg> = starts.iter().map(|&start| BlockArg::Value(start)).collect();
    let first = starts[found.counter];
    let shift = found.width.trailing_zeros();

    // The turns: counted and tested against the limit, unless they are known.
    let mut block = before;
    let mut cursor = FuncCursor::new(func).at_bottom(block);
    let counted = match found.turns {
        Turns::Known(_) => first,
        Turns::Counted => {
            let bound = value_of(&mut cursor, found.bound, pointer_type);
            let turns = cursor.ins().isub(bound, first);
            let fewest = cursor.ins().iconst(pointer_type, i64::try_from(limits.turns.max(1)).unwrap_or(i64::MAX));
            let enough = cursor.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, turns, fewest);
            let fills = match found.test {
                Test::Differs => enough,
                Test::Below => {
                    let below = cursor.ins().icmp(IntCC::UnsignedLessThan, first, bound);
                    cursor.ins().band(enough, below)
                }
            };
            block = guarded(func, block, fills, header, &untouched);
            turns
        }
    };

    // The value: one byte repeated, tested unless it is a constant or a single byte.
    if let Stored::Unknown(value) = found.stored
        && found.width > 1
    {
        let mut cursor = FuncCursor::new(func).at_bottom(block);
        let kind = cursor.func.dfg.value_type(value);
        let low = cursor.ins().iconst(kind, 0xff);
        let byte = cursor.ins().band(value, low);
        let ones = cursor.ins().iconst(kind, i64::from_ne_bytes([1; 8]) >> (64 - kind.bits()));
        let repeated = cursor.ins().imul(byte, ones);
        let is_repeated = cursor.ins().icmp(IntCC::Equal, value, repeated);
        block = guarded(func, block, is_repeated, header, &untouched);
    }

    let mut cursor = FuncCursor::new(func).at_bottom(block);
    let (chunk, bytes) = match found.turns {
        Turns::Known(count) => {
            let chunk = cursor.ins().iconst(pointer_type, count as i64);
            (chunk, cursor.ins().iconst(pointer_type, (count << shift) as i64))
        }
        Turns::Counted if shift == 0 => (counted, counted),
        Turns::Counted => {
            let most = cursor.ins().iconst(pointer_type, (largest(pointer_type) >> shift) as i64);
            let chunk = cursor.ins().umin(counted, most);
            let by = cursor.ins().iconst(pointer_type, i64::from(shift));
            (chunk, cursor.ins().ishl(chunk, by))
        }
    };

    let address = match found.place {
        Place::Pointer(index) => starts[index],
        Place::Indexed { base, index, shift: 0 } => {
            let base = value_of(&mut cursor, base, pointer_type);
            cursor.ins().iadd(base, starts[index])
        }
        Place::Indexed { base, index, shift } => {
            let base = value_of(&mut cursor, base, pointer_type);
            let by = cursor.ins().iconst(pointer_type, i64::from(shift));
            let scaled = cursor.ins().ishl(starts[index], by);
            cursor.ins().iadd(base, scaled)
        }
    };
    let address = if found.offset == 0 {
        address
    } else {
        let offset = cursor.ins().iconst(pointer_type, i64::from(found.offset));
        cursor.ins().iadd(address, offset)
    };
    let byte = match found.stored {
        Stored::Byte(byte) => cursor.ins().iconst(types::I32, i64::from(byte)),
        Stored::Unknown(value) => match cursor.func.dfg.value_type(value).bits() {
            64 => cursor.ins().ireduce(types::I32, value),
            32 => value,
            _ => cursor.ins().uextend(types::I32, value),
        },
    };
    cursor.ins().call(memset, &[address, byte, bytes]);

    let mut advanced = Vec::with_capacity(starts.len());
    for (&start, &step) in starts.iter().zip(&found.steps) {
        let value = match step {
            0 => start,
            1 => cursor.ins().iadd(start, chunk),
            step if step == i64::from(found.width) => cursor.ins().iadd(start, bytes),
            step => {
                let step = cursor.ins().iconst(pointer_type, step);
                let gained = cursor.ins().imul(chunk, step);
                cursor.ins().iadd(start, gained)
            }
        };
        advanced.push(BlockArg::Value(value));
    }
    cursor.ins().jump(header, &advanced);
}

/// A new block laid out just before the loop's header, cold when the header is.
fn new_block_before(func: &mut Function, header: Block) -> Block {
    let block = func.dfg.make_block();
    func.layout.insert_block(block, header);
    if func.layout.is_cold(header) {
        func.layout.set_cold(block);
    }
    block
}

/// Ends `block` in a branch on `holds`: to a new block when it does, into the loop as it was entered when it does
/// not. Gives the new block.
fn guarded(func: &mut Function, block: Block, holds: Value, header: Block, untouched: &[BlockArg]) -> Block {
    let next = new_block_before(func, header);
    FuncCursor::new(func).at_bottom(block).ins().brif(holds, next, &[], header, untouched);
    next
}

/// The largest number the address type holds.
fn largest(pointer_type: Type) -> u64 {
    u64::MAX >> (64 - pointer_type.bits())
}

fn value_of(cursor: &mut FuncCursor<'_>, fixed: Fixed, pointer_type: Type) -> Value {
    match fixed {
        Fixed::Outside(value) => value,
        Fixed::Constant(number) => cursor.ins().iconst(pointer_type, number),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMSET: ExternalName = ExternalName::LibCall(cranelift_codegen::ir::LibCall::Memset);

    /// Runs the pass on the one function of `text` with the limit at 16 turns, checks what it leaves, and says
    /// how many loops it took and how many calls the function then holds.
    fn filled(text: &str) -> (usize, usize) {
        let mut func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        let cfg = ControlFlowGraph::with_function(&func);
        let limits = Limits { turns: 16 };
        let found = find(&func, &cfg, types::I32, limits);
        write(&mut func, &found, types::I32, &MEMSET, limits);

        let flags = cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder());
        cranelift_codegen::verify_function(&func, &flags).unwrap();
        let insts = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
        let calls = insts.filter(|&inst| func.dfg.insts[inst].opcode().is_call()).count();
        (found.len(), calls)
    }

    /// The loop of `Vec::resize` with `turn` as the block that stores.
    fn resize_loop(turn: &str) -> String {
        format!(
            "function %f(i32, i32, i32, i32) -> i32 {{
                sig0 = (i32)
                fn0 = %g sig0
            block0(v0: i32, v1: i32, v2: i32, v3: i32):
                v4 = iconst.i32 1
                jump block1(v0, v4, v3)
            block1(v5: i32, v6: i32, v7: i32):
                v8 = icmp ult v6, v1
                brif v8, block2, block3
            block2:
                {turn}
                v9 = iconst.i32 4
                v10 = iadd v5, v9
                v11 = iadd v6, v4
                v12 = iadd v7, v4
                jump block1(v10, v11, v12)
            block3:
                return v7
            }}"
        )
    }

    #[test]
    fn a_counted_store_of_an_unknown_value_gets_a_fill_before_the_loop() {
        let (loops, calls) = filled(&resize_loop("store notrap v2, v5"));
        assert_eq!((loops, calls), (1, 1));
    }

    #[test]
    fn the_fill_enters_the_loop_with_every_parameter_advanced() {
        let text = resize_loop("store notrap v2, v5");
        let mut func = cranelift_reader::parse_functions(&text).unwrap().pop().unwrap();
        let cfg = ControlFlowGraph::with_function(&func);
        let limits = Limits { turns: 16 };
        let found = find(&func, &cfg, types::I32, limits);
        write(&mut func, &found, types::I32, &MEMSET, limits);

        let printed = func.display().to_string();
        let entry_goes_to_the_test = printed.contains("jump block4(v0, v4, v3)");
        let few_turns_enter_the_loop = printed.contains("block5, block1(v13, v14, v15)");
        let other_values_enter_the_loop = printed.contains("block6, block1(v13, v14, v15)");
        let fill_takes_the_bytes = printed.contains("call fn1(v13, v2, ");
        let paths = entry_goes_to_the_test && few_turns_enter_the_loop && other_values_enter_the_loop;
        assert!(paths && fill_takes_the_bytes, "{printed}");
        assert_eq!(found[0].steps, [4, 1, 1]);
    }

    #[test]
    fn a_constant_that_is_one_byte_repeated_needs_no_test_of_the_value() {
        let (loops, calls) = filled(&resize_loop("v20 = iconst.i32 -1\n store notrap v20, v5"));
        assert_eq!((loops, calls), (1, 1));
    }

    #[test]
    fn a_store_at_a_base_plus_the_scaled_counter_gets_a_fill() {
        let text = "function %f(i32, i32, i64) {
            block0(v0: i32, v1: i32, v2: i64):
                v3 = iconst.i32 0
                jump block1(v3)
            block1(v4: i32):
                v5 = icmp ne v4, v1
                brif v5, block2, block3
            block2:
                v6 = iconst.i32 3
                v7 = ishl v4, v6
                v8 = iadd v0, v7
                store notrap v2, v8+16
                v9 = iconst.i32 1
                v10 = iadd v4, v9
                jump block1(v10)
            block3:
                return
            }";
        assert_eq!(filled(text), (1, 1));
    }

    #[test]
    fn a_turn_spread_over_blocks_joined_by_jumps_is_one_turn() {
        let text = "function %f(i32, i32, i32) {
            block0(v0: i32, v1: i32, v2: i32):
                jump block1(v0)
            block1(v3: i32):
                v4 = icmp eq v3, v1
                brif v4, block4, block2
            block2:
                store notrap v2, v3
                jump block3
            block3:
                v5 = iconst.i32 1
                v6 = iadd v3, v5
                jump block1(v6)
            block4:
                return
            }";
        assert_eq!(filled(text), (0, 0), "a 4-byte store at a pointer that steps by one is not a fill");

        let bytes = text.replace("v2: i32", "v2: i8").replace("(i32, i32, i32)", "(i32, i32, i8)");
        assert_eq!(filled(&bytes), (1, 1));
    }

    /// A loop of constant turns, storing bytes at a base plus the counter, with `bound` as its last turn's end.
    fn constant_loop(bound: u32) -> String {
        format!(
            "function %f(i32) {{
            block0(v0: i32):
                v1 = iconst.i32 0
                jump block1(v1)
            block1(v2: i32):
                v3 = iconst.i32 {bound}
                v4 = icmp eq v2, v3
                brif v4, block3, block2
            block2:
                v5 = iconst.i8 0
                v6 = iadd v0, v2
                store notrap v5, v6
                v7 = iconst.i32 1
                v8 = iadd v2, v7
                jump block1(v8)
            block3:
                return
            }}"
        )
    }

    #[test]
    fn known_turns_get_a_fill_of_constant_length_and_no_test() {
        let text = constant_loop(10);
        let mut func = cranelift_reader::parse_functions(&text).unwrap().pop().unwrap();
        let cfg = ControlFlowGraph::with_function(&func);
        let limits = Limits { turns: 16 };
        let found = find(&func, &cfg, types::I32, limits);
        write(&mut func, &found, types::I32, &MEMSET, limits);

        let printed = func.display().to_string();
        let length_is_constant = printed.contains("v11 = iconst.i32 10") && printed.contains("call fn0(v12, v13, v11)");
        let no_test_before_the_loop = printed.matches("brif").count() == 1;
        assert!(length_is_constant && no_test_before_the_loop, "{printed}");
        assert_eq!(found[0].turns, Turns::Known(10));
    }

    #[test]
    fn known_turns_too_many_for_stores_and_too_few_for_a_call_are_left() {
        assert_eq!(filled(&constant_loop(17)), (1, 1), "17 turns are a call");
        assert_eq!(filled(&constant_loop(16)), (1, 1), "16 bytes are stores");
        let words = constant_loop(10).replace("iconst.i8 0", "iconst.i32 0").replace("iadd v0, v2", "iadd v0, v20");
        let words = words.replace("v6 = iadd", "v19 = iconst.i32 2\n v20 = ishl v2, v19\n v6 = iadd");
        assert_eq!(filled(&words), (0, 0), "10 turns of 4 bytes are neither");
        assert_eq!(filled(&constant_loop(0)), (0, 0), "no turn is no fill");
    }

    #[test]
    fn a_constant_of_differing_bytes_is_left() {
        let (loops, calls) = filled(&resize_loop("v20 = iconst.i32 258\n store notrap v20, v5"));
        assert_eq!((loops, calls), (0, 0));
    }

    #[test]
    fn a_second_store_a_load_or_a_call_in_the_turn_is_left() {
        let second = filled(&resize_loop("store notrap v2, v5\n store notrap v2, v0"));
        let load = filled(&resize_loop("v20 = load.i32 notrap v0\n store notrap v20, v5"));
        let call = filled(&resize_loop("store notrap v2, v5\n call fn0(v5)"));
        assert_eq!((second, load, call), ((0, 0), (0, 0), (0, 1)));
    }

    #[test]
    fn a_value_made_in_the_loop_is_left() {
        let (loops, calls) = filled(&resize_loop("v20 = iadd v6, v2\n store notrap v20, v5"));
        assert_eq!((loops, calls), (0, 0));
    }

    #[test]
    fn a_store_that_may_trap_is_left() {
        let (loops, calls) = filled(&resize_loop("store v2, v5"));
        assert_eq!((loops, calls), (0, 0));
    }

    #[test]
    fn a_signed_test_or_a_counter_that_steps_by_two_is_left() {
        let signed = resize_loop("store notrap v2, v5").replace("icmp ult v6, v1", "icmp slt v6, v1");
        let by_two = resize_loop("store notrap v2, v5").replace("v11 = iadd v6, v4", "v11 = iadd v6, v9");
        assert_eq!((filled(&signed), filled(&by_two)), ((0, 0), (0, 0)));
    }

    #[test]
    fn a_parameter_that_does_not_step_by_a_constant_is_left() {
        let doubled = resize_loop("store notrap v2, v5").replace("v12 = iadd v7, v4", "v12 = iadd v7, v7");
        assert_eq!(filled(&doubled), (0, 0));
    }
}
