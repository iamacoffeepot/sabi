//! Loops of a small known number of turns, written out turn by turn.
//!
//! The engine that runs the module does not unroll, so a loop like `for i in 1..4` pays on every turn for its
//! counter, its test and every branch on the counter inside it (a `match i`, an `if i != 0`), where three copies
//! with the counter a constant pay for none of them.
//!
//! A loop is taken when it is innermost and its header ends in a `brif` on an `icmp` of one header parameter, the
//! counter, with a constant, one arm staying in the loop and the other leaving it; every edge that enters the loop
//! passes one same constant for the counter; and every jump back passes the counter plus one same constant. The
//! counter's value on each turn is then known, and so is the turn the test ends the loop on: the test is worked
//! out on those values here, at the counter's width, signed or unsigned as the comparison says. The loop is left
//! alone when it turns more often than the limit, when its instructions times its turns exceed the size limit, or
//! when it holds a branch that is not a `jump`, `brif` or `br_table`.
//!
//! Each turn is a copy of the loop's blocks in which the counter is an `iconst`, the header's test is a `jump` to
//! the arm that stays, and each jump back goes to the next turn's header. After the last turn comes one more copy
//! of the header alone, whose test is a `jump` to the arm that leaves. Other ways out of the loop (a `break`, a
//! `return`, the `continue` of an outer loop) are copied as they are. A value of the loop that is used after it
//! then has one definition a turn: a block after the loop that several of them reach gets a parameter for it, as
//! any value that differs by path has. The value an edge out of a turn carries is that turn's, because a value
//! used after the loop is defined on every way to the edge within the same turn.
//!
//! The old loop's blocks are left in the function with nothing reaching them; the step that calls the pass removes
//! them. The branches on the counter inside each turn are left for the bounds fold, which decides them from the
//! constant, and the arithmetic on it for the mid-end.

use super::loop_idiom;
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    Block, BlockArg, BlockCall, Function, Inst, InstBuilder, InstructionData, JumpTableData, Opcode, Value, ValueDef,
    types,
};
use cranelift_codegen::loop_analysis::{Loop, LoopAnalysis};
use cranelift_codegen::packed_option::PackedOption;

/// What one run of the pass wrote out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Unrolled {
    /// Loops written out.
    pub(super) loops: usize,
    /// Turns written, over all of them.
    pub(super) turns: usize,
}

/// How far the pass goes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// The most turns a loop may make.
    pub(super) turns: usize,
    /// The most instructions the turns of one loop may hold: the loop's instructions times its turns.
    pub(super) size: usize,
}

/// Writes out every loop of a known small number of turns.
pub(super) fn unroll(func: &mut Function, limits: Limits) -> Unrolled {
    let mut done = Unrolled::default();
    // Nearly every function is left here, before any analysis of it is computed.
    if !tests_a_counter(func) {
        return done;
    }
    // Writing one loop out changes the graph, so the next is looked for afresh. The old loop is unreachable by
    // then and is not found again.
    while let Some(counted) = find(func, limits) {
        done.loops += 1;
        done.turns += counted.turns();
        write_out(func, &counted);
    }
    done
}

/// A loop whose turns are known, and what writing it out needs.
struct Counted {
    header: Block,
    /// The loop's blocks in reverse postorder: the header first, a definition before its uses.
    blocks: Vec<Block>,
    /// The counter's place among the header's parameters.
    counter: usize,
    /// The counter's value on each turn, then the value the header's test ends the loop on.
    values: Vec<u64>,
    /// Which arm of the header's `brif` stays in the loop, and which leaves.
    stay: usize,
    leave: usize,
    /// The branches that enter the loop.
    entries: Vec<Inst>,
    /// The reachable blocks outside the loop in reverse postorder: a block with one way in comes after it.
    outside: Vec<Block>,
    /// Each value of the loop that an instruction outside it uses.
    leaving: Vec<Value>,
    /// The instructions outside the loop that use one, with their blocks.
    users: Vec<(Inst, Block)>,
}

impl Counted {
    fn turns(&self) -> usize {
        self.values.len() - 1
    }
}

/// The first loop that can be written out, by the loops' numbers.
fn find(func: &Function, limits: Limits) -> Option<Counted> {
    let cfg = ControlFlowGraph::with_function(func);
    let domtree = DominatorTree::with_function(func, &cfg);
    let mut nest = LoopAnalysis::new();
    nest.compute(func, &cfg, &domtree);

    let mut holds_a_loop: SecondaryMap<Loop, bool> = SecondaryMap::new();
    for lp in nest.loops() {
        if let Some(parent) = nest.loop_parent(lp) {
            holds_a_loop[parent] = true;
        }
    }
    let graph = Graph { cfg: &cfg, domtree: &domtree, nest: &nest };
    nest.loops().filter(|&lp| !holds_a_loop[lp]).find_map(|lp| counted(func, &graph, lp, limits))
}

struct Graph<'a> {
    cfg: &'a ControlFlowGraph,
    domtree: &'a DominatorTree,
    nest: &'a LoopAnalysis,
}

/// One side of the header's comparison.
#[derive(Clone, Copy)]
enum Side {
    /// The header's parameter at this place.
    Parameter(usize),
    Constant(u64),
}

fn counted(func: &Function, graph: &Graph<'_>, lp: Loop, limits: Limits) -> Option<Counted> {
    let header = graph.nest.loop_header(lp);
    let inside = |block: Block| graph.nest.innermost_loop(block) == Some(lp);
    let Test { arms, cond, counter, bound, counter_first } = test(func, header)?;
    let first_stays = inside(arms[0].block(&func.dfg.value_lists));
    let second_stays = inside(arms[1].block(&func.dfg.value_lists));
    let (stay, leave) = match (first_stays, second_stays) {
        (true, false) => (0, 1),
        (false, true) => (1, 0),
        _ => return None,
    };
    let bits = func.dfg.value_type(func.dfg.block_params(header)[counter]).bits();
    let mask = u64::MAX >> (u64::BITS - bits);

    let mut entries = Vec::new();
    let mut starts = Vec::new();
    let mut steps = Vec::new();
    for edge in graph.cfg.pred_iter(header) {
        let back = inside(edge.block);
        if !back {
            entries.push(edge.inst);
        }
        let calls = func.dfg.insts[edge.inst].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
        for call in calls.iter().filter(|call| call.block(&func.dfg.value_lists) == header) {
            let BlockArg::Value(passed) = call.args(&func.dfg.value_lists).nth(counter)? else {
                return None;
            };
            match back {
                true => steps.push(step(func, header, counter, passed)?),
                false => starts.push(constant(func, passed)?),
            }
        }
    }
    let start = *starts.first()?;
    let by = *steps.first()?;
    let one_start = starts.iter().all(|&other| other == start);
    let one_step = steps.iter().all(|&other| other == by);
    let moves = by & mask != 0;
    let counts = one_start && one_step && moves;
    if !counts {
        return None;
    }

    let mut values = Vec::new();
    let mut current = start & mask;
    loop {
        values.push(current);
        let holds = match counter_first {
            true => compare(cond, current, bound & mask, bits),
            false => compare(cond, bound & mask, current, bits),
        };
        let stays = holds == (stay == 0);
        if !stays {
            break;
        }
        if values.len() > limits.turns {
            return None;
        }
        current = current.wrapping_add(by) & mask;
    }
    let turns = values.len() - 1;
    if turns == 0 {
        return None;
    }

    let blocks: Vec<Block> = graph.domtree.cfg_rpo().copied().filter(|&block| inside(block)).collect();
    let instructions = || blocks.iter().flat_map(|&block| func.layout.block_insts(block));
    // A `nop` is no instruction of the module: the frontend leaves one a block, and only a mid-end run removes
    // them.
    let written = instructions().filter(|&inst| func.dfg.insts[inst].opcode() != Opcode::Nop).count();
    let small = written.saturating_mul(turns) <= limits.size;
    let copies = instructions().all(|inst| {
        let opcode = func.dfg.insts[inst].opcode();
        !opcode.is_branch() || matches!(opcode, Opcode::Jump | Opcode::Brif | Opcode::BrTable)
    });
    if !(small && copies) {
        return None;
    }

    let outside: Vec<Block> = graph.domtree.cfg_rpo().copied().filter(|&block| !inside(block)).collect();
    let mut leaving: Vec<Value> = Vec::new();
    let mut users = Vec::new();
    for &block in &outside {
        for inst in func.layout.block_insts(block) {
            let mut uses_one = false;
            for value in func.dfg.inst_values(inst).map(|value| func.dfg.resolve_aliases(value)) {
                if home(func, value).is_some_and(inside) {
                    uses_one = true;
                    if !leaving.contains(&value) {
                        leaving.push(value);
                    }
                }
            }
            if uses_one {
                users.push((inst, block));
            }
        }
    }
    Some(Counted { header, blocks, counter, values, stay, leave, entries, outside, leaving, users })
}

/// The test a block ends in, when it is a `brif` on a comparison of one of the block's own parameters with a
/// constant.
struct Test {
    arms: [BlockCall; 2],
    cond: IntCC,
    /// The compared parameter's place among the block's.
    counter: usize,
    bound: u64,
    /// Whether the parameter is the comparison's left side.
    counter_first: bool,
}

fn test(func: &Function, header: Block) -> Option<Test> {
    let InstructionData::Brif { arg, blocks: arms, .. } = func.dfg.insts[func.layout.last_inst(header)?] else {
        return None;
    };
    let ValueDef::Result(compared, 0) = func.dfg.value_def(func.dfg.resolve_aliases(arg)) else {
        return None;
    };
    let InstructionData::IntCompare { cond, args, .. } = func.dfg.insts[compared] else {
        return None;
    };
    let (counter, bound, counter_first) = match args.map(|value| side(func, header, value)) {
        [Some(Side::Parameter(place)), Some(Side::Constant(bound))] => (place, bound, true),
        [Some(Side::Constant(bound)), Some(Side::Parameter(place))] => (place, bound, false),
        _ => return None,
    };
    Some(Test { arms, cond, counter, bound, counter_first })
}

/// Whether some block ends in the test a counted loop's header ends in and is passed a constant for the tested
/// parameter by some branch: what every loop this pass takes has, read from the instructions alone. It costs one
/// look at each block's last instruction, and a second over the branches only when the first found a test.
fn tests_a_counter(func: &Function) -> bool {
    let tests: Vec<(Block, usize)> =
        func.layout.blocks().filter_map(|block| test(func, block).map(|found| (block, found.counter))).collect();
    if tests.is_empty() {
        return false;
    }

    let pool = &func.dfg.value_lists;
    let starts = |call: &BlockCall| {
        let target = call.block(pool);
        let place = tests.iter().find(|&&(block, _)| block == target).map(|&(_, place)| place);
        let passed = place.and_then(|place| call.args(pool).nth(place));
        match passed {
            Some(BlockArg::Value(value)) => constant(func, value).is_some(),
            _ => false,
        }
    };
    let last_insts = func.layout.blocks().filter_map(|block| func.layout.last_inst(block));
    let mut calls = last_insts
        .flat_map(|inst| func.dfg.insts[inst].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables));
    calls.any(starts)
}

/// What one side of the header's comparison is, when it is the header's own parameter or a constant.
fn side(func: &Function, header: Block, value: Value) -> Option<Side> {
    let value = func.dfg.resolve_aliases(value);
    match func.dfg.value_def(value) {
        ValueDef::Param(block, place) if block == header => Some(Side::Parameter(place)),
        _ => constant(func, value).map(Side::Constant),
    }
}

/// The constant a value is, read through arithmetic on constants as the loop idioms read it: without a mid-end
/// run before this step a bound arrives as `udiv (imul 1, 4), 4`.
fn constant(func: &Function, value: Value) -> Option<u64> {
    loop_idiom::const_int(func, value).map(i64::cast_unsigned)
}

/// The constant a jump back adds to the counter, when what it passes is the counter plus a constant.
fn step(func: &Function, header: Block, counter: usize, passed: Value) -> Option<u64> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(passed)) else {
        return None;
    };
    let InstructionData::Binary { opcode: Opcode::Iadd, args } = func.dfg.insts[inst] else {
        return None;
    };
    match args.map(|value| side(func, header, value)) {
        [Some(Side::Parameter(place)), Some(Side::Constant(by))] if place == counter => Some(by),
        [Some(Side::Constant(by)), Some(Side::Parameter(place))] if place == counter => Some(by),
        _ => None,
    }
}

/// The block that defines a value: its instruction's, or the block it is a parameter of.
fn home(func: &Function, value: Value) -> Option<Block> {
    match func.dfg.value_def(value) {
        ValueDef::Result(inst, _) => func.layout.inst_block(inst),
        ValueDef::Param(block, _) => Some(block),
        ValueDef::Union(..) => None,
    }
}

/// The comparison's outcome on two values of `bits` bits, each held zero-extended.
fn compare(cond: IntCC, left: u64, right: u64, bits: u32) -> bool {
    let signed = |value: u64| (value << (u64::BITS - bits)).cast_signed() >> (u64::BITS - bits);
    match cond {
        IntCC::Equal => left == right,
        IntCC::NotEqual => left != right,
        IntCC::UnsignedLessThan => left < right,
        IntCC::UnsignedLessThanOrEqual => left <= right,
        IntCC::UnsignedGreaterThan => left > right,
        IntCC::UnsignedGreaterThanOrEqual => left >= right,
        IntCC::SignedLessThan => signed(left) < signed(right),
        IntCC::SignedLessThanOrEqual => signed(left) <= signed(right),
        IntCC::SignedGreaterThan => signed(left) > signed(right),
        IntCC::SignedGreaterThanOrEqual => signed(left) >= signed(right),
    }
}

/// One turn's copy of the loop: the block and the value each of the loop's became.
#[derive(Default)]
struct Turn {
    blocks: SecondaryMap<Block, PackedOption<Block>>,
    values: SecondaryMap<Value, PackedOption<Value>>,
}

impl Turn {
    /// The value an operand is in this turn: its copy when the loop defines it, else itself.
    fn value(&self, func: &Function, value: Value) -> Value {
        let value = func.dfg.resolve_aliases(value);
        self.values[value].expand().unwrap_or(value)
    }

    fn header(&self, counted: &Counted) -> Block {
        self.blocks[counted.header].expand().expect("every turn has a copy of the header")
    }
}

fn write_out(func: &mut Function, counted: &Counted) {
    // The blocks of every turn first, so that a turn can name the next one's header. The last entry is the copy
    // of the header alone that leaves.
    let mut turns: Vec<Turn> = Vec::new();
    for (number, &count) in counted.values.iter().enumerate() {
        let whole = number < counted.turns();
        let copied = match whole {
            true => counted.blocks.as_slice(),
            false => &counted.blocks[..1],
        };
        let mut turn = Turn::default();
        for &block in copied {
            let copy = func.dfg.make_block();
            func.layout.insert_block(copy, counted.header);
            if func.layout.is_cold(block) {
                func.layout.set_cold(copy);
            }
            turn.blocks[block] = copy.into();

            let parameters = func.dfg.block_params(block).to_vec();
            for (place, parameter) in parameters.into_iter().enumerate() {
                let ty = func.dfg.value_type(parameter);
                let counts = block == counted.header && place == counted.counter;
                let becomes = match counts {
                    true => FuncCursor::new(func).at_bottom(copy).ins().iconst(ty, count.cast_signed()),
                    false => func.dfg.append_block_param(copy, ty),
                };
                turn.values[parameter] = becomes.into();
            }
        }
        turns.push(turn);
    }

    for number in 0..turns.len() {
        let whole = number < counted.turns();
        let arm = match whole {
            true => counted.stay,
            false => counted.leave,
        };
        // A jump back out of the last whole turn goes to the header that leaves; that header has none.
        let next = turns[(number + 1).min(turns.len() - 1)].header(counted);
        let copied: Vec<Block> =
            counted.blocks.iter().copied().filter(|&block| turns[number].blocks[block].is_some()).collect();
        for block in copied {
            let insts: Vec<Inst> = func.layout.block_insts(block).collect();
            for inst in insts {
                copy_inst(func, counted, &mut turns[number], Place { block, inst, arm, next });
            }
        }
    }

    let first = turns[0].header(counted);
    for &entry in &counted.entries {
        let dfg = &mut func.dfg;
        let calls = dfg.insts[entry].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables);
        for call in calls {
            if call.block(&dfg.value_lists) == counted.header {
                call.set_block(first, &mut dfg.value_lists);
                call.remove(counted.counter, &mut dfg.value_lists);
            }
        }
    }

    if counted.leaving.is_empty() {
        return;
    }
    let cfg = ControlFlowGraph::with_function(func);
    let mut parts: SecondaryMap<Block, Part> = SecondaryMap::new();
    for &block in &counted.blocks {
        parts[block] = Part::Old;
        for (number, turn) in turns.iter().enumerate() {
            if let Some(copy) = turn.blocks[block].expand() {
                parts[copy] = Part::Turn(number);
            }
        }
    }
    let after = After { cfg: &cfg, parts: &parts, turns: &turns };
    for &value in &counted.leaving {
        carry_out(func, counted, &after, value);
    }
}

/// An instruction of the loop, and where its copy goes.
#[derive(Clone, Copy)]
struct Place {
    block: Block,
    inst: Inst,
    /// The arm of the header's test this turn takes.
    arm: usize,
    /// The header a jump back from this turn reaches.
    next: Block,
}

fn copy_inst(func: &mut Function, counted: &Counted, turn: &mut Turn, place: Place) {
    let Place { block, inst, arm, .. } = place;
    let into = turn.blocks[block].expand().expect("the block is copied in this turn");
    let data = func.dfg.insts[inst];
    let branch = match data {
        InstructionData::Jump { opcode, destination } => {
            let destination = copy_call(func, counted, turn, place, destination);
            InstructionData::Jump { opcode, destination }
        }
        InstructionData::Brif { blocks, .. } if block == counted.header => {
            let destination = copy_call(func, counted, turn, place, blocks[arm]);
            InstructionData::Jump { opcode: Opcode::Jump, destination }
        }
        InstructionData::Brif { opcode, arg, blocks } => {
            let arg = turn.value(func, arg);
            let blocks = blocks.map(|call| copy_call(func, counted, turn, place, call));
            InstructionData::Brif { opcode, arg, blocks }
        }
        InstructionData::BranchTable { opcode, arg, table } => {
            let arg = turn.value(func, arg);
            let default = func.dfg.jump_tables[table].default_block();
            let entries = func.dfg.jump_tables[table].as_slice().to_vec();
            let default = copy_call(func, counted, turn, place, default);
            let entries: Vec<BlockCall> =
                entries.into_iter().map(|call| copy_call(func, counted, turn, place, call)).collect();
            let table = func.create_jump_table(JumpTableData::new(default, &entries));
            InstructionData::BranchTable { opcode, arg, table }
        }
        _ => {
            let operands: Vec<Value> = func.dfg.inst_values(inst).map(|value| turn.value(func, value)).collect();
            let copy = func.dfg.clone_inst(inst);
            func.dfg.overwrite_inst_values(copy, operands.into_iter());
            func.layout.append_inst(copy, into);
            func.set_srcloc(copy, func.srcloc(inst));

            let results = func.dfg.inst_results(inst).to_vec();
            let copies = func.dfg.inst_results(copy).to_vec();
            for (result, becomes) in results.into_iter().zip(copies) {
                turn.values[result] = becomes.into();
            }
            return;
        }
    };
    let copy = func.dfg.make_inst(branch);
    func.dfg.make_inst_results(copy, types::INVALID);
    func.layout.append_inst(copy, into);
    func.set_srcloc(copy, func.srcloc(inst));
}

/// A branch destination as one turn has it: a block of the loop is this turn's copy, the header is the next
/// turn's and is not passed the counter, a block outside the loop is itself.
fn copy_call(func: &mut Function, counted: &Counted, turn: &Turn, place: Place, call: BlockCall) -> BlockCall {
    let target = call.block(&func.dfg.value_lists);
    let back = target == counted.header;
    let block = match back {
        true => place.next,
        false => turn.blocks[target].expand().unwrap_or(target),
    };
    let passed: Vec<BlockArg> = call.args(&func.dfg.value_lists).collect();
    let passed: Vec<BlockArg> = passed
        .into_iter()
        .enumerate()
        .filter(|&(at, _)| !(back && at == counted.counter))
        .map(|(_, arg)| match arg {
            BlockArg::Value(value) => BlockArg::Value(turn.value(func, value)),
            other => other,
        })
        .collect();
    func.dfg.block_call(block, &passed)
}

/// Which part of the function a block is once the turns are written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Part {
    /// Not of the loop: the code before and after it.
    #[default]
    Outside,
    /// The old loop, which nothing reaches any more.
    Old,
    /// The copy made for the turn of this number.
    Turn(usize),
}

/// The function once the turns are written: its edges, and which part each block is.
struct After<'a> {
    cfg: &'a ControlFlowGraph,
    parts: &'a SecondaryMap<Block, Part>,
    turns: &'a [Turn],
}

/// What each block after the loop holds of one of the loop's values on entry.
type Held = SecondaryMap<Block, PackedOption<Value>>;

impl After<'_> {
    /// What an edge out of `source` carries of the loop's `value`: the turn's own definition out of a turn, the
    /// old definition out of the old loop, and what the block holds otherwise. A block outside the loop that
    /// holds nothing is one nothing reaches (the old blocks of a loop this run wrote out before, which are not
    /// removed yet): its edge is never taken and carries the old definition, as the old loop's edges do.
    fn leaves(&self, held: &Held, source: Block, value: Value) -> Value {
        match self.parts[source] {
            Part::Turn(number) => self.turns[number].values[value]
                .expand()
                .expect("a value used after the loop is defined in the turn left"),
            Part::Old => value,
            Part::Outside => held[source].expand().unwrap_or(value),
        }
    }
}

/// Gives every use after the loop of one of its values the definition that reaches it. The blocks that need the
/// value are those a use is reached from without passing the loop; each is dominated by the old definition, so
/// walking back from the uses ends at the turns. A block several edges enter gets a parameter, passed on each
/// edge what its source holds; a block one edge enters holds what its source does.
fn carry_out(func: &mut Function, counted: &Counted, after: &After<'_>, value: Value) {
    let mut needs: SecondaryMap<Block, bool> = SecondaryMap::new();
    let mut work: Vec<Block> = Vec::new();
    for &(inst, block) in &counted.users {
        let uses = func.dfg.inst_values(inst).any(|operand| func.dfg.resolve_aliases(operand) == value);
        if uses && !needs[block] {
            needs[block] = true;
            work.push(block);
        }
    }
    while let Some(block) = work.pop() {
        for edge in after.cfg.pred_iter(block) {
            let source = edge.block;
            let outside = after.parts[source] == Part::Outside;
            if outside && !needs[source] {
                needs[source] = true;
                work.push(source);
            }
        }
    }

    // In reverse postorder a block with one way in comes after that way's source.
    let ty = func.dfg.value_type(value);
    let mut held = Held::new();
    let mut joins: Vec<Block> = Vec::new();
    for &block in counted.outside.iter().filter(|&&block| needs[block]) {
        let mut live = after.cfg.pred_iter(block).filter(|edge| after.parts[edge.block] != Part::Old);
        let holds = match (live.next(), live.next()) {
            (Some(only), None) => after.leaves(&held, only.block, value),
            _ => {
                joins.push(block);
                func.dfg.append_block_param(block, ty)
            }
        };
        held[block] = holds.into();
    }

    for &join in &joins {
        let edges: Vec<(Block, Inst)> = after.cfg.pred_iter(join).map(|edge| (edge.block, edge.inst)).collect();
        for (source, inst) in edges {
            let passed = BlockArg::Value(after.leaves(&held, source, value));
            let dfg = &mut func.dfg;
            let calls = dfg.insts[inst].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables);
            for call in calls {
                if call.block(&dfg.value_lists) == join {
                    call.append_argument(passed, &mut dfg.value_lists);
                }
            }
        }
    }

    for &(inst, block) in &counted.users {
        let Some(holds) = held[block].expand() else {
            continue;
        };
        let operands: Vec<Value> = func.dfg.inst_values(inst).collect();
        let renamed: Vec<Value> = operands
            .into_iter()
            .map(|operand| match func.dfg.resolve_aliases(operand) == value {
                true => holds,
                false => operand,
            })
            .collect();
        func.dfg.overwrite_inst_values(inst, renamed.into_iter());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_codegen::Context;
    use cranelift_codegen::settings::{self, Flags};

    const ROOMY: Limits = Limits { turns: 8, size: 256 };

    /// Runs the pass, checks what it returns, removes what nothing reaches as the step does, and checks again.
    fn unrolled(text: &str, limits: Limits) -> (Function, Unrolled) {
        let mut func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        let flags = Flags::new(settings::builder());
        cranelift_codegen::verify_function(&func, &flags).unwrap();
        let done = unroll(&mut func, limits);
        cranelift_codegen::verify_function(&func, &flags).unwrap();

        let mut context = Context::for_function(func);
        context.compute_cfg();
        context.compute_domtree();
        context.eliminate_unreachable_code(&flags).unwrap();
        cranelift_codegen::verify_function(&context.func, &flags).unwrap();
        (context.func, done)
    }

    fn loops(func: &Function) -> usize {
        let cfg = ControlFlowGraph::with_function(func);
        let domtree = DominatorTree::with_function(func, &cfg);
        let mut nest = LoopAnalysis::new();
        nest.compute(func, &cfg, &domtree);
        nest.loops().count()
    }

    fn count(func: &Function, opcode: Opcode) -> usize {
        let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
        instructions.filter(|&inst| func.dfg.insts[inst].opcode() == opcode).count()
    }

    /// A loop that stores a running sum once a turn. `{start}` is the counter's first value, `{test}` the header's
    /// comparison of the counter `v3`, `{step}` what a turn adds to it; the bound `v0` is the function's argument.
    fn summing(ty: &str, start: &str, test: &str, step: &str) -> String {
        format!(
            "function u0:0({ty}, i32) -> i32 system_v {{
            block0(v0: {ty}, v20: i32):
                v1 = iconst.{ty} {start}
                v2 = iconst.i32 0
                jump block1(v1, v2)
            block1(v3: {ty}, v4: i32):
                v5 = iconst.{ty} 4
                v6 = {test}
                brif v6, block2, block3
            block2:
                v7 = iadd v4, v4
                store notrap v7, v20
                v8 = {step}
                v9 = iadd v3, v8
                jump block1(v9, v7)
            block3:
                return v4
            }}"
        )
    }

    #[test]
    fn three_turns_are_three_copies_and_no_loop() {
        let text = summing("i32", "1", "icmp ult v3, v5", "iconst.i32 1");
        let (func, done) = unrolled(&text, ROOMY);
        assert_eq!(done, Unrolled { loops: 1, turns: 3 });
        assert_eq!(loops(&func), 0);
        assert_eq!(count(&func, Opcode::Store), 3);
        assert_eq!(count(&func, Opcode::Brif), 0);
    }

    #[test]
    fn the_counter_may_be_the_comparison_s_right_side() {
        let text = summing("i32", "2", "icmp ugt v5, v3", "iconst.i32 1");
        let (func, done) = unrolled(&text, ROOMY);
        assert_eq!(done, Unrolled { loops: 1, turns: 2 });
        assert_eq!(count(&func, Opcode::Store), 2);
    }

    /// The loop as no mid-end run has folded it: the bound is `(1 * 12) / 4` and the step `1 * 1`. Catches a
    /// constant read only when it is one `iconst`.
    #[test]
    fn a_bound_and_a_step_written_as_arithmetic_on_constants_count() {
        let bound =
            "v31 = iconst.i32 1\n v32 = iconst.i32 12\n v5 = iconst.i32 4\n v34 = imul v31, v32\n v33 = udiv v34, v5";
        let text = summing("i32", "0", "icmp ult v3, v33", "imul v31, v31").replace("v5 = iconst.i32 4", bound);
        let (func, done) = unrolled(&text, ROOMY);
        assert_eq!(done, Unrolled { loops: 1, turns: 3 });
        assert_eq!(count(&func, Opcode::Store), 3);
    }

    /// The unsound neighbour: a bound that divides by zero is no constant, so the loop is left as it is.
    #[test]
    fn a_bound_that_divides_by_zero_is_no_constant() {
        let bound = "v5 = iconst.i32 4\n v32 = iconst.i32 0\n v33 = udiv v5, v32";
        let text = summing("i32", "0", "icmp ult v3, v33", "iconst.i32 1").replace("v5 = iconst.i32 4", bound);
        let (func, done) = unrolled(&text, ROOMY);
        assert_eq!(done, Unrolled::default());
        assert_eq!(loops(&func), 1);
    }

    /// Catches a `nop` counted against the size limit: the frontend leaves one a block until a mid-end run. The
    /// loop is eight instructions a turn without the two, and three turns of ten would be over the limit.
    #[test]
    fn a_nop_is_not_counted_against_the_size_limit() {
        let text = summing("i32", "1", "icmp ult v3, v5", "iconst.i32 1")
            .replace("v7 = iadd v4, v4", "nop\n nop\n v7 = iadd v4, v4");
        let (_, done) = unrolled(&text, Limits { turns: 8, size: 24 });
        assert_eq!(done, Unrolled { loops: 1, turns: 3 });
    }

    /// Catches a turn count worked out at another width than the counter's, or unsigned where the test is signed:
    /// 3, 2, 1 pass `> 0` and 0 does not, with the step written as the 32-bit pattern of -1.
    #[test]
    fn a_signed_count_down_turns_as_often_as_the_loop_did() {
        let text = summing("i32", "3", "icmp sgt v3, v2", "iconst.i32 0xffff_ffff");
        let (func, done) = unrolled(&text, ROOMY);
        assert_eq!(done, Unrolled { loops: 1, turns: 3 });
        assert_eq!(count(&func, Opcode::Store), 3);
    }

    /// Catches a counter followed past its width: an 8-bit counter from 254 by 1 is 254, 255, 0, 1.
    #[test]
    fn a_counter_wraps_at_its_own_width() {
        let text = summing("i8", "0xfe", "icmp ne v3, v1", "iconst.i8 1")
            .replace("v1 = iconst.i8 0xfe", "v1 = iconst.i8 1\n v30 = iconst.i8 0xfe")
            .replace("jump block1(v1, v2)", "jump block1(v30, v2)");
        let (func, done) = unrolled(&text, ROOMY);
        assert_eq!(done, Unrolled { loops: 1, turns: 3 });
        assert_eq!(count(&func, Opcode::Store), 3);
    }

    #[test]
    fn a_bound_that_is_not_a_constant_is_left() {
        let text = summing("i32", "1", "icmp ult v3, v0", "iconst.i32 1");
        let (func, done) = unrolled(&text, ROOMY);
        assert_eq!(done, Unrolled::default());
        assert_eq!(loops(&func), 1);
    }

    #[test]
    fn a_start_that_is_not_a_constant_is_left() {
        let text = summing("i32", "1", "icmp ult v3, v5", "iconst.i32 1")
            .replace("jump block1(v1, v2)", "jump block1(v0, v2)");
        let (func, done) = unrolled(&text, ROOMY);
        assert_eq!(done, Unrolled::default());
        assert_eq!(loops(&func), 1);
    }

    #[test]
    fn a_step_that_is_not_a_constant_is_left() {
        let text = summing("i32", "1", "icmp ult v3, v5", "iadd v0, v0");
        let (func, done) = unrolled(&text, ROOMY);
        assert_eq!(done, Unrolled::default());
        assert_eq!(loops(&func), 1);
    }

    /// Catches a step taken from something other than the counter: here the jump back passes the sum plus one.
    #[test]
    fn a_jump_back_that_passes_another_value_plus_a_constant_is_left() {
        let text =
            summing("i32", "1", "icmp ult v3, v5", "iconst.i32 1").replace("v9 = iadd v3, v8", "v9 = iadd v4, v8");
        let (func, done) = unrolled(&text, ROOMY);
        assert_eq!(done, Unrolled::default());
        assert_eq!(loops(&func), 1);
    }

    #[test]
    fn a_loop_of_more_turns_than_the_limit_is_left() {
        let text = summing("i32", "1", "icmp ult v3, v5", "iconst.i32 1");
        let two_turns = Limits { turns: 2, size: 256 };
        let (func, done) = unrolled(&text, two_turns);
        assert_eq!(done, Unrolled::default());
        assert_eq!(loops(&func), 1);

        let never_ends = summing("i32", "0", "icmp ne v3, v5", "iconst.i32 3");
        let (func, done) = unrolled(&never_ends, ROOMY);
        assert_eq!(done, Unrolled::default());
        assert_eq!(loops(&func), 1);
    }

    /// The loop holds eight instructions: three turns are 24.
    #[test]
    fn the_size_limit_counts_the_loop_s_instructions_times_its_turns() {
        let text = summing("i32", "1", "icmp ult v3, v5", "iconst.i32 1");
        let (func, done) = unrolled(&text, Limits { turns: 8, size: 23 });
        assert_eq!(done, Unrolled::default());
        assert_eq!(loops(&func), 1);

        let (func, done) = unrolled(&text, Limits { turns: 8, size: 24 });
        assert_eq!(done.loops, 1);
        assert_eq!(loops(&func), 0);
    }

    /// Catches a value of the loop left with its old definition after the loop: `v7` is loaded in the body and
    /// returned from the block a `break` reaches, which three turns now enter; the header's own way out returns the
    /// counter, which is the constant the test ended on.
    #[test]
    fn a_value_used_after_a_break_is_the_turn_s_own() {
        let text = "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                v1 = iconst.i32 1
                jump block1(v1)
            block1(v3: i32):
                v5 = iconst.i32 4
                v6 = icmp ult v3, v5
                brif v6, block2, block3
            block2:
                v7 = load.i32 notrap v0
                v10 = icmp eq v7, v3
                brif v10, block4, block5
            block5:
                v8 = iconst.i32 1
                v9 = iadd v3, v8
                jump block1(v9)
            block4:
                v11 = iadd v7, v3
                jump block6
            block3:
                jump block6
            block6:
                v12 = iadd v3, v3
                return v12
            }";
        let (func, done) = unrolled(text, ROOMY);
        assert_eq!(done, Unrolled { loops: 1, turns: 3 });
        assert_eq!(loops(&func), 0);
        assert_eq!(count(&func, Opcode::Load), 3);
        let break_block = Block::from_u32(4);
        let join = Block::from_u32(6);
        assert_eq!(func.dfg.block_params(break_block).len(), 2);
        assert_eq!(func.dfg.block_params(join).len(), 1);
    }

    /// The inner loop is written out first; the outer then holds no loop and is written out too, each of its two
    /// turns holding the inner one's two.
    #[test]
    fn a_loop_that_held_a_loop_is_written_out_once_the_inner_one_is() {
        let text = "function u0:0(i32) system_v {
            block0(v0: i32):
                v1 = iconst.i32 0
                jump block1(v1)
            block1(v2: i32):
                v3 = iconst.i32 2
                v4 = icmp ult v2, v3
                brif v4, block2, block6
            block2:
                v5 = iconst.i32 0
                jump block3(v5)
            block3(v6: i32):
                v7 = iconst.i32 2
                v8 = icmp ult v6, v7
                brif v8, block4, block5
            block4:
                v9 = iadd v2, v6
                store notrap v9, v0
                v10 = iconst.i32 1
                v11 = iadd v6, v10
                jump block3(v11)
            block5:
                v12 = iconst.i32 1
                v13 = iadd v2, v12
                jump block1(v13)
            block6:
                return
            }";
        let (func, done) = unrolled(text, ROOMY);
        assert_eq!(done, Unrolled { loops: 2, turns: 4 });
        assert_eq!(loops(&func), 0);
        assert_eq!(count(&func, Opcode::Store), 4);
    }

    /// Catches a fault on the second loop of one run: the inner loop's old blocks are still in the function,
    /// unreachable, when the outer loop is written out, and one of them branches to the block after both loops
    /// that uses the outer loop's `v20`. That edge must be passed something, though nothing takes it.
    #[test]
    fn a_break_out_of_two_loops_carries_the_outer_loop_s_value() {
        let text = "function u0:0(i32) -> i32 system_v {
            block0(v0: i32):
                v1 = iconst.i32 0
                jump block1(v1)
            block1(v2: i32):
                v3 = iconst.i32 2
                v4 = icmp ult v2, v3
                brif v4, block2, block7
            block2:
                v20 = load.i32 notrap v0
                v5 = iconst.i32 0
                jump block3(v5)
            block3(v6: i32):
                v7 = iconst.i32 2
                v8 = icmp ult v6, v7
                brif v8, block4, block6
            block4:
                v9 = load.i32 notrap v0+4
                v10 = icmp eq v9, v6
                brif v10, block8, block5
            block5:
                v11 = iconst.i32 1
                v12 = iadd v6, v11
                jump block3(v12)
            block6:
                v13 = iconst.i32 1
                v14 = iadd v2, v13
                jump block1(v14)
            block7:
                v15 = iconst.i32 0
                return v15
            block8:
                return v20
            }";
        let (func, done) = unrolled(text, ROOMY);
        assert_eq!(done, Unrolled { loops: 2, turns: 4 });
        assert_eq!(loops(&func), 0);
        assert_eq!(count(&func, Opcode::Load), 6);
        assert_eq!(func.dfg.block_params(Block::from_u32(8)).len(), 1);
    }

    /// A loop tested at its foot: the header ends in a jump, and the pass reads only a header's own test.
    #[test]
    fn a_loop_tested_at_its_foot_is_left() {
        let text = "function u0:0(i32) system_v {
            block0(v0: i32):
                v1 = iconst.i32 0
                jump block1(v1)
            block1(v2: i32):
                store notrap v2, v0
                jump block2
            block2:
                v3 = iconst.i32 1
                v4 = iadd v2, v3
                v5 = iconst.i32 3
                v6 = icmp ult v4, v5
                brif v6, block1(v4), block3
            block3:
                return
            }";
        let (func, done) = unrolled(text, ROOMY);
        assert_eq!(done, Unrolled::default());
        assert_eq!(loops(&func), 1);
    }

    /// Catches a `br_table` copied with the old loop's table, whose entries would name the old blocks.
    #[test]
    fn a_table_branch_in_the_loop_names_its_own_turn_s_blocks() {
        let text = "function u0:0(i32) system_v {
            block0(v0: i32):
                v1 = iconst.i32 0
                jump block1(v1)
            block1(v2: i32):
                v3 = iconst.i32 2
                v4 = icmp ult v2, v3
                brif v4, block2, block6
            block2:
                br_table v2, block3, [block4, block3]
            block3:
                store notrap v2, v0
                jump block5
            block4:
                store notrap v2, v0+4
                jump block5
            block5:
                v5 = iconst.i32 1
                v6 = iadd v2, v5
                jump block1(v6)
            block6:
                return
            }";
        let (func, done) = unrolled(text, ROOMY);
        assert_eq!(done, Unrolled { loops: 1, turns: 2 });
        assert_eq!(loops(&func), 0);
        assert_eq!(count(&func, Opcode::BrTable), 2);
        assert_eq!(count(&func, Opcode::Store), 4);
    }
}
