//! Loop-invariant code motion on optimised Cranelift IR.
//!
//! Cranelift's mid-end hoists pure operations out of loops while it lays a function out again, but it forgets a
//! loop the first time its walk of the dominator tree steps outside it: in a loop with an exit in its middle (the
//! panic block of a bounds check, an early return), the blocks laid out after that exit keep their invariant
//! operations. It never hoists a load or a conditional trap.
//!
//! This pass moves three kinds of instruction from a loop to the block before it (the preheader), each only when
//! every value it uses is defined outside the loop:
//! - **pure operations**, from the blocks every turn of the loop passes through (those that dominate every jump
//!   back to the header) and that are not cold. They cannot trap and read no memory, so running one that the loop
//!   would have skipped changes nothing, but one taken from a side path would run on every entry for a turn that
//!   seldom needs it. An address that is a value plus a constant and is only ever the address of loads and stores
//!   stays too: the lowering writes it into each access for nothing;
//! - **loads**, only where the loop runs them on every entry before anything that could stop it: in the header, or
//!   in the blocks the header falls into without a branch, with nothing before them that can trap, call or fail to
//!   return. Such a load runs the first time the header runs, which is every time the preheader does, even when the
//!   loop body runs zero times. And only when no store and no call anywhere in the loop can write the bytes it
//!   reads: a store is ruled out only at the same base address with a range of offsets that does not meet the
//!   load's, or to another frame slot; a call is never ruled out. A load from a frame slot, inside the slot, cannot
//!   trap and its address is the frame's whatever block computes it, so it also leaves from any block every turn
//!   passes, with its address written again before the loop. Once a load has left, every other load of the same
//!   bytes in the loop is that value;
//! - **conditional traps**, under the same position rule as loads and with no store before them either, so that
//!   memory is as it was when the trap fires.
//!
//! A loop whose header is entered from more than one block, or from a block that also branches elsewhere, gets a
//! preheader of its own. Loops are taken innermost first, so what leaves an inner loop can leave the outer one too.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::{EntityRef, SecondaryMap};
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{
    Block, BlockArg, ExternalName, Function, GlobalValueData, Inst, InstBuilder, InstructionData, Opcode, StackSlot,
    Value, ValueDef,
};
use cranelift_codegen::loop_analysis::{Loop, LoopAnalysis};

/// What one run of the pass moved out of loops.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Hoisted {
    /// Pure operations.
    pub(super) pure: usize,
    /// Loads.
    pub(super) loads: usize,
    /// Conditional traps.
    pub(super) checks: usize,
    /// Loads left in a loop that read the bytes a moved load read, replaced by its value.
    pub(super) merged: usize,
    /// Preheader blocks made.
    pub(super) preheaders: usize,
}

impl Hoisted {
    pub(super) const fn any(self) -> bool {
        self.pure > 0 || self.loads > 0 || self.checks > 0
    }
}

/// Which parts of the pass run. Each can be turned off alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Parts {
    /// Operations with no effect. The step leaves this off: see `pipeline::hoist`.
    pub(super) pure: bool,
    pub(super) loads: bool,
    /// Loads through a pointer (any load that is not of a frame slot's own bytes). The step leaves this off: see
    /// `pipeline::hoist`. Needs `loads`.
    pub(super) pointer_loads: bool,
    pub(super) checks: bool,
    /// Loads from a frame slot taken from any block every turn passes. Needs `loads`.
    pub(super) frame_loads: bool,
    /// Loads of the bytes a moved load read replaced by its value. Needs `loads`.
    pub(super) merge_loads: bool,
}

impl Parts {
    #[cfg(test)]
    pub(super) const ALL: Self =
        Self { pure: true, loads: true, pointer_loads: true, checks: true, frame_loads: true, merge_loads: true };
}

/// Moves loop-invariant instructions to loop preheaders, with every part on.
#[cfg(test)]
pub(super) fn hoist(func: &mut Function) -> Hoisted {
    hoist_parts(func, Parts::ALL)
}

/// The most stores a loop may hold for its loads to be considered: each load is compared with each store.
const STORE_LIMIT: usize = 64;

/// How far an address is followed through `iadd` with a constant to find its base.
const ADDRESS_DEPTH: usize = 8;

/// Moves loop-invariant instructions to loop preheaders.
pub(super) fn hoist_parts(func: &mut Function, parts: Parts) -> Hoisted {
    let mut stats = Hoisted::default();
    // Most bodies hold no loop, and are left here before any analysis of them is computed.
    if !branches_back(func) {
        return stats;
    }
    let mut cfg = ControlFlowGraph::with_function(func);
    let mut domtree = DominatorTree::with_function(func, &cfg);
    let mut nest = LoopAnalysis::new();
    nest.compute(func, &cfg, &domtree);
    if nest.loops().next().is_none() {
        return stats;
    }
    let beyond_addresses = used_beyond_addresses(func);

    // The blocks of each loop, inner loops' blocks included, in reverse postorder: a definition comes before its
    // uses in the same turn of the loop.
    let mut members: SecondaryMap<Loop, Vec<Block>> = SecondaryMap::new();
    for &block in domtree.cfg_rpo() {
        let mut enclosing = nest.innermost_loop(block);
        while let Some(lp) = enclosing {
            members[lp].push(block);
            enclosing = nest.loop_parent(lp);
        }
    }

    let mut innermost_first: Vec<(usize, Loop)> = nest.loops().map(|lp| (depth(&nest, lp), lp)).collect();
    innermost_first.sort_by_key(|&(depth, lp)| (std::cmp::Reverse(depth), lp.index()));

    let mut inside: SecondaryMap<Block, bool> = SecondaryMap::new();
    for (_, lp) in innermost_first {
        let header = nest.loop_header(lp);
        let blocks = std::mem::take(&mut members[lp]);
        for &block in &blocks {
            inside[block] = true;
        }

        let graph = Graph { cfg: &cfg, domtree: &domtree, beyond_addresses: &beyond_addresses };
        let plan = plan(func, &graph, header, &blocks, &inside, parts, &mut stats);
        if !plan.moves.is_empty() {
            let preheader = match existing_preheader(func, &cfg, header, &inside) {
                Some(block) => block,
                None => {
                    let made = make_preheader(func, &cfg, header, &inside);
                    stats.preheaders += 1;
                    cfg.compute(func);
                    domtree.compute(func, &cfg);
                    // The new block is part of every loop around this one, just before this loop's header.
                    let mut enclosing = nest.loop_parent(lp);
                    while let Some(outer) = enclosing {
                        let at = members[outer].iter().position(|&block| block == header);
                        if let Some(at) = at {
                            members[outer].insert(at, made);
                        }
                        enclosing = nest.loop_parent(outer);
                    }
                    made
                }
            };
            if let Some(jump) = func.layout.last_inst(preheader) {
                for step in plan.moves {
                    let inst = match step {
                        Move::Whole(inst) => inst,
                        Move::FrameLoad { inst, slot, offset } => {
                            readdress(func, inst, slot, offset, jump);
                            inst
                        }
                    };
                    func.layout.remove_inst(inst);
                    func.layout.insert_inst(inst, jump);
                }
            }
            for (inst, value) in plan.merges {
                let result = func.dfg.first_result(inst);
                func.dfg.clear_results(inst);
                func.dfg.change_to_alias(result, value);
                func.layout.remove_inst(inst);
                stats.merged += 1;
            }
        }

        for &block in &blocks {
            inside[block] = false;
        }
    }

    stats
}

/// Whether some block ends in a branch to itself or to a block laid out before it. Every loop has one, however
/// its blocks are laid out: no cycle goes only forward through an order. It costs one look at each block's last
/// instruction.
pub(super) fn branches_back(func: &Function) -> bool {
    let mut laid_out: SecondaryMap<Block, bool> = SecondaryMap::new();
    for block in func.layout.blocks() {
        laid_out[block] = true;
        let Some(last) = func.layout.last_inst(block) else {
            continue;
        };
        let calls = func.dfg.insts[last].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
        let mut targets = calls.iter().map(|call| call.block(&func.dfg.value_lists));
        if targets.any(|target| laid_out[target]) {
            return true;
        }
    }
    false
}

pub(super) fn depth(nest: &LoopAnalysis, lp: Loop) -> usize {
    let mut depth = 0;
    let mut enclosing = nest.loop_parent(lp);
    while let Some(outer) = enclosing {
        depth += 1;
        enclosing = nest.loop_parent(outer);
    }
    depth
}

/// What the plan for one loop reads of the function around it.
struct Graph<'a> {
    cfg: &'a ControlFlowGraph,
    domtree: &'a DominatorTree,
    /// For each value, whether anything uses it other than as the address of a load or a store.
    beyond_addresses: &'a SecondaryMap<Value, bool>,
}

/// For each value, whether anything uses it other than as the address of a load or a store.
fn used_beyond_addresses(func: &Function) -> SecondaryMap<Value, bool> {
    let mut beyond: SecondaryMap<Value, bool> = SecondaryMap::new();
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            let address = match func.dfg.insts[inst] {
                InstructionData::Load { arg, .. } => Some(arg),
                InstructionData::Store { args, .. } => Some(args[1]),
                _ => None,
            };
            let address_at = func.dfg.inst_args(inst).iter().position(|&arg| Some(arg) == address);
            for (at, value) in func.dfg.inst_values(inst).enumerate() {
                if Some(at) != address_at {
                    beyond[func.dfg.resolve_aliases(value)] = true;
                }
            }
        }
    }
    beyond
}

/// Whether `inst` is a value plus a constant that only loads and stores use, as their address.
fn folds_into_accesses(func: &Function, inst: Inst, beyond_addresses: &SecondaryMap<Value, bool>) -> bool {
    let InstructionData::Binary { opcode: Opcode::Iadd, args } = func.dfg.insts[inst] else {
        return false;
    };
    let offset_known = args.iter().any(|&arg| constant(func, func.dfg.resolve_aliases(arg)).is_some());
    let only_addresses = !beyond_addresses[func.dfg.first_result(inst)];
    offset_known && only_addresses
}

/// One instruction that leaves a loop.
enum Move {
    /// As it is.
    Whole(Inst),
    /// A load from a frame slot whose address was computed inside the loop: it leaves with the address written
    /// again, as `offset` bytes into `slot`.
    FrameLoad { inst: Inst, slot: StackSlot, offset: i32 },
}

/// What one loop gives up.
struct Plan {
    /// The instructions to move, in an order that keeps each after the ones it uses.
    moves: Vec<Move>,
    /// Loads that stay behind but read the bytes a moved load read, each with that load's result.
    merges: Vec<(Inst, Value)>,
}

/// Gives a load that is about to leave its loop an address of its own, before `at`: `offset` bytes into `slot`.
fn readdress(func: &mut Function, load: Inst, slot: StackSlot, offset: i32, at: Inst) {
    let InstructionData::Load { arg, .. } = func.dfg.insts[load] else {
        return;
    };
    let pointer_type = func.dfg.value_type(arg);
    let address = FuncCursor::new(func).at_inst(at).ins().stack_addr(pointer_type, slot, offset);
    if let InstructionData::Load { arg, offset, .. } = &mut func.dfg.insts[load] {
        *arg = address;
        *offset = 0.into();
    }
}

/// What one loop gives up: the instructions to move and the loads they stand for.
fn plan(
    func: &Function,
    graph: &Graph<'_>,
    header: Block,
    blocks: &[Block],
    inside: &SecondaryMap<Block, bool>,
    parts: Parts,
    stats: &mut Hoisted,
) -> Plan {
    let effects = Effects::of(func, blocks);
    let chain = header_chain(func, graph.cfg, header, inside);
    let latches: Vec<Block> =
        graph.cfg.pred_iter(header).map(|back| back.block).filter(|&block| inside[block]).collect();

    let mut moves = Vec::new();
    let mut merges = Vec::new();
    let mut moved_loads: Vec<(Location, Inst)> = Vec::new();
    let mut leaving: SecondaryMap<Value, bool> = SecondaryMap::new();
    // Along the header's chain: whether everything so far is certain to complete, and whether nothing so far
    // stored.
    let mut reached = true;
    let mut untouched = true;
    for &block in blocks {
        // Nothing leaves a cold block, but one on the header's chain still decides what follows it: a call or a
        // trap in a cold header comes before everything in the block it falls into.
        let on_chain = chain.contains(&block);
        let cold = func.layout.is_cold(block);
        if cold && !on_chain {
            continue;
        }
        let every_turn = latches.iter().all(|&latch| graph.domtree.block_dominates(block, latch));
        for inst in func.layout.block_insts(block) {
            let invariant = func.dfg.inst_values(inst).all(|value| defined_outside(func, inside, &leaving, value));
            let kind = Kind::of(func, inst);
            // A load of bytes a moved load already read is that load's value, wherever it stands.
            let earlier = match &kind {
                Kind::Load { location, .. } if parts.merge_loads => twin(func, &moved_loads, location, inst),
                _ => None,
            };
            if let Some(by) = earlier {
                merges.push((inst, func.dfg.first_result(by)));
                leaving[func.dfg.first_result(inst)] = true;
                continue;
            }
            let certain = on_chain && reached;
            let wanted = match &kind {
                Kind::Pure => {
                    let worth_it = every_turn && !folds_into_accesses(func, inst, graph.beyond_addresses);
                    parts.pure && invariant && worth_it
                }
                Kind::Load { location, traps } => {
                    let addressable = i32::try_from(location.offset).is_ok();
                    let of_frame = addressable && location.within_slot(func);
                    let frame = parts.frame_loads && of_frame;
                    let offered = parts.pointer_loads || of_frame;
                    let runs_first = certain && (untouched || !traps);
                    let fixed_place = invariant || frame;
                    let safe_here = runs_first || (frame && every_turn);
                    parts.loads && offered && fixed_place && safe_here && !effects.may_write(func, location)
                }
                Kind::Check => parts.checks && invariant && certain && untouched,
                Kind::Store | Kind::Fixed | Kind::Other => false,
            };
            let take = wanted && !cold;
            if take {
                let step = match kind {
                    Kind::Pure => {
                        stats.pure += 1;
                        Move::Whole(inst)
                    }
                    Kind::Load { location, .. } => {
                        stats.loads += 1;
                        let step = location.frame_move(inst, invariant);
                        moved_loads.push((location, inst));
                        step
                    }
                    _ => {
                        stats.checks += 1;
                        Move::Whole(inst)
                    }
                };
                for &result in func.dfg.inst_results(inst) {
                    leaving[result] = true;
                }
                moves.push(step);
                continue;
            }
            if on_chain {
                reached &= kind.completes();
                untouched &= !matches!(kind, Kind::Store);
            }
        }
    }

    // Loads the walk passed before their twin was planned, and those in cold blocks.
    let searched: &[Block] = if moved_loads.is_empty() {
        &[]
    } else {
        blocks
    };
    for &block in searched {
        for inst in func.layout.block_insts(block) {
            let Some(location) = Location::read_by(func, inst) else {
                continue;
            };
            let result = func.dfg.first_result(inst);
            let settled = leaving[result] || !parts.merge_loads;
            if settled {
                continue;
            }
            if let Some(by) = twin(func, &moved_loads, &location, inst) {
                merges.push((inst, func.dfg.first_result(by)));
            }
        }
    }
    Plan { moves, merges }
}

/// The moved load that reads exactly what the load `inst` at `location` reads, when one is planned.
fn twin(func: &Function, moved: &[(Location, Inst)], location: &Location, inst: Inst) -> Option<Inst> {
    moved.iter().find(|(place, by)| location.same_bytes(place) && same_read(func, inst, *by)).map(|&(_, by)| by)
}

/// Whether two loads read in the same way: one opcode, one result type, one set of flags.
pub(super) fn same_read(func: &Function, one: Inst, other: Inst) -> bool {
    let (
        InstructionData::Load { opcode, flags, .. },
        InstructionData::Load { opcode: other_opcode, flags: other_flags, .. },
    ) = (func.dfg.insts[one], func.dfg.insts[other])
    else {
        return false;
    };
    let same_type =
        func.dfg.value_type(func.dfg.first_result(one)) == func.dfg.value_type(func.dfg.first_result(other));
    opcode == other_opcode && same_type && func.dfg.mem_flags[flags] == func.dfg.mem_flags[other_flags]
}

/// Whether `value` is defined outside the loop, or by an instruction already planned to leave it.
pub(super) fn defined_outside(
    func: &Function,
    inside: &SecondaryMap<Block, bool>,
    leaving: &SecondaryMap<Value, bool>,
    value: Value,
) -> bool {
    let value = func.dfg.resolve_aliases(value);
    if leaving[value] {
        return true;
    }
    let block = match func.dfg.value_def(value) {
        ValueDef::Result(inst, _) => func.layout.inst_block(inst),
        ValueDef::Param(block, _) => Some(block),
        ValueDef::Union(..) => None,
    };
    block.is_some_and(|block| !inside[block])
}

/// The header and the blocks it runs into without a branch: each is entered only by the unconditional jump that
/// ends the one before. Whatever the loop does, entering the header runs these in order.
pub(super) fn header_chain(
    func: &Function,
    cfg: &ControlFlowGraph,
    header: Block,
    inside: &SecondaryMap<Block, bool>,
) -> Vec<Block> {
    let mut chain = vec![header];
    let mut block = header;
    while let Some(last) = func.layout.last_inst(block)
        && let InstructionData::Jump { opcode: Opcode::Jump, destination } = func.dfg.insts[last]
    {
        let next = destination.block(&func.dfg.value_lists);
        let one_way_in = cfg.pred_iter(next).count() == 1;
        let fresh = !chain.contains(&next);
        if !(inside[next] && one_way_in && fresh) {
            break;
        }
        chain.push(next);
        block = next;
    }
    chain
}

/// What an instruction is to this pass.
enum Kind {
    /// No trap, no memory, no side effect: may run where the loop would have skipped it.
    Pure,
    /// A load of known place and width. `traps` is false when the instruction is marked as never trapping.
    Load { location: Location, traps: bool },
    /// A conditional trap.
    Check,
    /// A store that is certain to complete.
    Store,
    /// A constant or an address the lowering writes as an immediate, or a plain jump: completes, and is cheaper
    /// left where it is.
    Fixed,
    /// Anything else: may trap, call, branch or not return.
    Other,
}

impl Kind {
    fn of(func: &Function, inst: Inst) -> Self {
        let data = func.dfg.insts[inst];
        let opcode = data.opcode();
        match data {
            InstructionData::UnaryImm { .. }
            | InstructionData::UnaryIeee16 { .. }
            | InstructionData::UnaryIeee32 { .. }
            | InstructionData::UnaryIeee64 { .. }
            | InstructionData::UnaryConst { .. }
            | InstructionData::UnaryGlobalValue { .. }
            | InstructionData::FuncAddr { .. } => return Kind::Fixed,
            InstructionData::StackAddr { .. } => return Kind::Fixed,
            // The jump that ends a block of the header's chain: the next block runs.
            InstructionData::Jump { opcode: Opcode::Jump, .. } => return Kind::Fixed,
            InstructionData::CondTrap { .. } => return Kind::Check,
            InstructionData::Load { flags, .. } => {
                let traps = !func.dfg.mem_flags[flags].notrap();
                return match Location::read_by(func, inst) {
                    Some(location) => Kind::Load { location, traps },
                    None => Kind::Other,
                };
            }
            InstructionData::Store { flags, .. } if func.dfg.mem_flags[flags].notrap() => return Kind::Store,
            _ => {}
        }
        let effect_free = !opcode.can_load()
            && !opcode.can_store()
            && !opcode.can_trap()
            && !opcode.is_call()
            && !opcode.is_branch()
            && !opcode.is_return()
            && !opcode.is_terminator()
            && !opcode.other_side_effects();
        let has_result = !func.dfg.inst_results(inst).is_empty();
        if effect_free && has_result {
            Kind::Pure
        } else if effect_free {
            // A `nop`: completes, nothing to move.
            Kind::Fixed
        } else {
            Kind::Other
        }
    }

    /// Whether the instructions after this one in its block are certain to run.
    fn completes(&self) -> bool {
        match self {
            Kind::Pure | Kind::Store | Kind::Fixed => true,
            Kind::Load { traps, .. } => !traps,
            Kind::Check | Kind::Other => false,
        }
    }
}

/// What an address is an offset from.
#[derive(Clone, PartialEq, Eq)]
enum Base {
    Slot(StackSlot),
    Symbol(ExternalName),
    Value(Value),
}

/// The bytes `[offset, offset + size)` from a base, in addresses that wrap at `width` bits.
#[derive(Clone)]
pub(super) struct Location {
    base: Base,
    offset: i64,
    size: i64,
    width: u32,
}

impl Location {
    /// The bytes a load reads. `None` for a load this pass does not move.
    pub(super) fn read_by(func: &Function, inst: Inst) -> Option<Self> {
        match func.dfg.insts[inst] {
            InstructionData::Load { opcode, arg, offset, .. } => {
                let size = match opcode {
                    Opcode::Load => i64::from(func.dfg.value_type(func.dfg.first_result(inst)).bytes()),
                    Opcode::Uload8 | Opcode::Sload8 => 1,
                    Opcode::Uload16 | Opcode::Sload16 => 2,
                    Opcode::Uload32 | Opcode::Sload32 => 4,
                    _ => return None,
                };
                Some(Self::at(func, arg, i64::from(i32::from(offset)), size))
            }
            _ => None,
        }
    }

    /// The bytes a store writes. `None` for an instruction whose reach is not known.
    pub(super) fn written_by(func: &Function, inst: Inst) -> Option<Self> {
        match func.dfg.insts[inst] {
            InstructionData::Store { opcode, args, offset, .. } => {
                let size = match opcode {
                    Opcode::Store => i64::from(func.dfg.value_type(args[0]).bytes()),
                    Opcode::Istore8 => 1,
                    Opcode::Istore16 => 2,
                    Opcode::Istore32 => 4,
                    _ => return None,
                };
                Some(Self::at(func, args[1], i64::from(i32::from(offset)), size))
            }
            _ => None,
        }
    }

    /// `size` bytes at `address + offset`, with the address followed to its base through constant additions.
    fn at(func: &Function, address: Value, offset: i64, size: i64) -> Self {
        let mut address = func.dfg.resolve_aliases(address);
        let mut offset = offset;
        let width = func.dfg.value_type(address).bits();
        for _ in 0..ADDRESS_DEPTH {
            let ValueDef::Result(inst, 0) = func.dfg.value_def(address) else {
                break;
            };
            match func.dfg.insts[inst] {
                InstructionData::StackAddr { stack_slot, offset: more, .. } => {
                    let offset = offset.wrapping_add(i64::from(i32::from(more)));
                    return Self { base: Base::Slot(stack_slot), offset, size, width };
                }
                InstructionData::UnaryGlobalValue { opcode: Opcode::SymbolValue, global_value } => {
                    let GlobalValueData::Symbol { name, offset: more, .. } = &func.global_values[global_value] else {
                        break;
                    };
                    let offset = offset.wrapping_add(more.bits());
                    return Self { base: Base::Symbol(name.clone()), offset, size, width };
                }
                InstructionData::Binary { opcode: Opcode::Iadd, args } => {
                    let first = func.dfg.resolve_aliases(args[0]);
                    let second = func.dfg.resolve_aliases(args[1]);
                    let (rest, constant) = match (constant(func, first), constant(func, second)) {
                        (_, Some(constant)) => (first, constant),
                        (Some(constant), _) => (second, constant),
                        _ => break,
                    };
                    address = rest;
                    offset = offset.wrapping_add(constant);
                }
                _ => break,
            }
        }
        Self { base: Base::Value(address), offset, size, width }
    }

    /// Whether the two can be shown to share no byte. Two different frame slots share none when each access lies
    /// inside its slot. Otherwise only the same base with ranges that do not meet is taken as proof: two different
    /// values, or a value and a slot or a symbol, may be the same address.
    pub(super) fn apart_from(&self, other: &Self, func: &Function) -> bool {
        if self.base == other.base {
            return self.clear_of(other);
        }
        match (&self.base, &other.base) {
            (Base::Slot(_), Base::Slot(_)) => self.within_slot(func) && other.within_slot(func),
            _ => false,
        }
    }

    /// Whether the two are the same bytes: one base, one start, one size.
    pub(super) fn same_bytes(&self, other: &Self) -> bool {
        let comparable = self.width == other.width && (1..=64).contains(&self.width);
        if !comparable {
            return false;
        }
        let mask = u64::MAX >> (64 - self.width);
        let apart = other.offset.wrapping_sub(self.offset).cast_unsigned() & mask;
        self.base == other.base && apart == 0 && self.size == other.size
    }

    /// Whether the two are offsets from one base, so that their starts can be told apart by [`Location::start`].
    pub(super) fn same_base(&self, other: &Self) -> bool {
        self.base == other.base && self.width == other.width
    }

    /// Where the bytes start from the base, as a signed distance at the width of an address: `base + 0xffff_fffc`
    /// starts at -4 in 32 bits. `None` at a width no address has.
    pub(super) fn start(&self) -> Option<i64> {
        let known = (1..=64).contains(&self.width);
        known.then(|| {
            let unused = u64::BITS - self.width;
            (self.offset << unused) >> unused
        })
    }

    /// How many bytes there are.
    pub(super) fn bytes(&self) -> i64 {
        self.size
    }

    /// How the load `inst` of these bytes leaves its loop. One whose address the loop computes can only be a load
    /// from a frame slot, and takes a new address with it.
    fn frame_move(&self, inst: Inst, address_outside: bool) -> Move {
        match (&self.base, i32::try_from(self.offset)) {
            (Base::Slot(slot), Ok(offset)) if !address_outside => Move::FrameLoad { inst, slot: *slot, offset },
            _ => Move::Whole(inst),
        }
    }

    /// Whether two ranges from one base share no byte. The distance between the two starts is taken as the
    /// addresses themselves are added, wrapping at their width: `base - 4` may be written as `base + 0xffff_fffc`,
    /// and eight bytes stored there reach the first four at `base`.
    fn clear_of(&self, other: &Self) -> bool {
        let comparable = self.width == other.width && (1..=64).contains(&self.width);
        if !comparable {
            return false;
        }
        let mask = u64::MAX >> (64 - self.width);
        let ahead = other.offset.wrapping_sub(self.offset).cast_unsigned() & mask;
        let behind = self.offset.wrapping_sub(other.offset).cast_unsigned() & mask;
        ahead >= self.size.cast_unsigned() && behind >= other.size.cast_unsigned()
    }

    fn within_slot(&self, func: &Function) -> bool {
        let Base::Slot(slot) = self.base else {
            return false;
        };
        let slot_size = i64::from(func.sized_stack_slots[slot].size);
        self.offset >= 0 && self.offset.saturating_add(self.size) <= slot_size
    }
}

fn constant(func: &Function, value: Value) -> Option<i64> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
        _ => None,
    }
}

/// What a loop may write.
pub(super) struct Effects {
    /// A call, or an instruction that writes memory in a way this pass does not follow: it may write anything.
    anything: bool,
    stores: Vec<Location>,
}

impl Effects {
    pub(super) fn of(func: &Function, blocks: &[Block]) -> Self {
        let mut effects = Self { anything: false, stores: Vec::new() };
        for &block in blocks {
            for inst in func.layout.block_insts(block) {
                let opcode = func.dfg.insts[inst].opcode();
                let writes = opcode.can_store() || opcode.is_call() || opcode.other_side_effects();
                if !writes {
                    continue;
                }
                match Location::written_by(func, inst) {
                    Some(location) if effects.stores.len() < STORE_LIMIT => effects.stores.push(location),
                    _ => effects.anything = true,
                }
            }
        }
        effects
    }

    pub(super) fn may_write(&self, func: &Function, read: &Location) -> bool {
        self.anything || self.stores.iter().any(|store| !store.apart_from(read, func))
    }
}

/// The one block that enters the loop, when it does nothing else afterwards: it ends in a jump to the header.
pub(super) fn existing_preheader(
    func: &Function,
    cfg: &ControlFlowGraph,
    header: Block,
    inside: &SecondaryMap<Block, bool>,
) -> Option<Block> {
    let mut entries = cfg.pred_iter(header).filter(|entry| !inside[entry.block]);
    let (Some(only), None) = (entries.next(), entries.next()) else {
        return None;
    };
    let ends_in_jump = matches!(func.dfg.insts[only.inst], InstructionData::Jump { opcode: Opcode::Jump, .. });
    let is_last = func.layout.last_inst(only.block) == Some(only.inst);
    (ends_in_jump && is_last).then_some(only.block)
}

/// Puts a new block on every edge that enters the loop: it takes the header's parameters and passes them on.
pub(super) fn make_preheader(
    func: &mut Function,
    cfg: &ControlFlowGraph,
    header: Block,
    inside: &SecondaryMap<Block, bool>,
) -> Block {
    let preheader = func.dfg.make_block();
    func.layout.insert_block(preheader, header);
    if func.layout.is_cold(header) {
        func.layout.set_cold(preheader);
    }

    let entries: Vec<Inst> =
        cfg.pred_iter(header).filter(|entry| !inside[entry.block]).map(|entry| entry.inst).collect();
    for inst in entries {
        let dfg = &mut func.dfg;
        let calls = dfg.insts[inst].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables);
        for call in calls {
            if call.block(&dfg.value_lists) == header {
                call.set_block(preheader, &mut dfg.value_lists);
            }
        }
    }

    let types: Vec<_> = func.dfg.block_params(header).iter().map(|&param| func.dfg.value_type(param)).collect();
    let passed: Vec<BlockArg> =
        types.into_iter().map(|ty| BlockArg::Value(func.dfg.append_block_param(preheader, ty))).collect();
    FuncCursor::new(func).at_bottom(preheader).ins().jump(header, &passed);
    preheader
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

    /// The number of the block that holds the instruction defining value `number`.
    fn home(func: &Function, number: u32) -> u32 {
        let ValueDef::Result(inst, _) = func.dfg.value_def(Value::from_u32(number)) else {
            panic!("v{number} is not an instruction's result");
        };
        func.layout.inst_block(inst).unwrap().as_u32()
    }

    /// Whether `block` holds an instruction of `opcode`.
    fn holds(func: &Function, block: u32, opcode: Opcode) -> bool {
        func.layout.block_insts(Block::from_u32(block)).any(|inst| func.dfg.insts[inst].opcode() == opcode)
    }

    /// A scanning loop: the header loads its bound through `v0` on every turn, the body reads a byte.
    /// `{before}` is put at the top of the header and `{body}` at the top of the body.
    fn scan(before: &str, body: &str) -> String {
        format!(
            "function u0:0(i32, i32) -> i32 system_v {{
                fn0 = u0:1(i32) system_v
            block0(v0: i32, v1: i32):
                jump block1(v1)
            block1(v2: i32):
                {before}
                v3 = load.i32 notrap v0+8
                v4 = icmp ult v2, v3
                brif v4, block2, block3
            block2:
                {body}
                v5 = uload8.i32 notrap v2
                v6 = iconst.i32 1
                v7 = iadd v2, v6
                jump block1(v7)
            block3:
                return v2
            }}"
        )
    }

    #[test]
    fn header_load_of_a_scanning_loop_moves_to_the_block_before_it() {
        let mut func = parse(&scan("", ""));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted { pure: 0, loads: 1, checks: 0, merged: 0, preheaders: 0 });
        verify(&func);
        assert_eq!(home(&func, 3), 0, "{}", func.display());
    }

    #[test]
    fn body_load_stays_because_the_body_may_run_zero_times() {
        // `v8` is invariant, but the loop reaches it only when the guard passes.
        let mut func = parse(&scan("", "v8 = load.i32 notrap v0+4"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.loads, 1);
        assert_eq!(home(&func, 8), 2, "{}", func.display());
    }

    #[test]
    fn load_stays_when_the_loop_stores_through_another_pointer() {
        let mut func = parse(&scan("", "store notrap v2, v1"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn load_stays_when_the_loop_stores_the_bytes_it_reads() {
        let mut func = parse(&scan("", "store notrap v2, v0+8"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn load_stays_when_a_store_overlaps_part_of_it() {
        // A two-byte store at offset 7 writes byte 8.
        let mut func = parse(&scan("", "istore16 notrap v2, v0+7"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn load_moves_when_the_loop_stores_beside_it_at_the_same_base() {
        // Bytes 4..8 of `v0` are written, bytes 8..12 are read.
        let mut func = parse(&scan("", "store notrap v2, v0+4"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.loads, 1);
        verify(&func);
    }

    #[test]
    fn load_through_a_pointer_stays_with_its_part_off() {
        // The same loop as above: the load is safe to move, and the step is told not to take loads through pointers.
        let mut func = parse(&scan("", "store notrap v2, v0+4"));

        let hoisted = hoist_parts(&mut func, Parts { pointer_loads: false, ..Parts::ALL });

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn load_stays_when_the_loop_calls() {
        let mut func = parse(&scan("", "call fn0(v2)"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn load_stays_behind_an_instruction_that_may_trap() {
        // If the division traps, the load never ran.
        let mut func = parse(&scan("v9 = udiv v1, v0", ""));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.loads, 0);
    }

    #[test]
    fn load_of_an_address_the_loop_changes_stays() {
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                jump block1(v0)
            block1(v2: i32):
                v3 = load.i32 notrap v2
                brif v3, block2, block3
            block2:
                v4 = iconst.i32 4
                v5 = iadd v2, v4
                jump block1(v5)
            block3:
                return v2
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn pure_operation_past_an_exit_in_the_middle_of_the_loop_moves() {
        // The mid-end leaves `v6` in block3: it lays block4 out first and forgets the loop.
        let mut func = parse(
            "function u0:0(i32, i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32, v2: i32):
                v3 = iconst.i32 0
                jump block1(v3)
            block1(v4: i32):
                v5 = icmp ult v4, v0
                brif v5, block2, block5
            block2:
                brif v4, block3, block4
            block3:
                v6 = isub v1, v2
                v7 = iadd v4, v6
                jump block1(v7)
            block4:
                return v4
            block5:
                return v1
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted { pure: 1, loads: 0, checks: 0, merged: 0, preheaders: 0 });
        verify(&func);
        assert_eq!(home(&func, 6), 0, "{}", func.display());
    }

    #[test]
    fn constants_and_frame_addresses_stay() {
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
                ss0 = explicit_slot 8
            block0(v0: i32, v1: i32):
                jump block1(v1)
            block1(v2: i32):
                v3 = iconst.i32 7
                v4 = stack_addr.i32 ss0
                v5 = iadd v2, v3
                v6 = icmp ult v5, v4
                brif v6, block1(v5), block2
            block2:
                return v2
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn pure_operation_in_a_cold_block_stays() {
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                jump block1(v1)
            block1(v2: i32):
                brif v2, block2, block3
            block2 cold:
                v3 = imul v0, v0
                v4 = iadd v2, v3
                jump block1(v4)
            block3:
                return v2
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn loop_entered_by_a_branch_gets_a_block_of_its_own() {
        // block0 enters the loop on one arm only: what is hoisted must not run on the other.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                brif v0, block1(v1), block3
            block1(v2: i32):
                v3 = imul v0, v0
                v4 = isub v2, v3
                brif v4, block1(v4), block2
            block2:
                return v4
            block3:
                return v1
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted { pure: 1, loads: 0, checks: 0, merged: 0, preheaders: 1 });
        verify(&func);
        let made = home(&func, 3);
        assert!(made != 0 && made != 1, "{}", func.display());
    }

    #[test]
    fn what_leaves_an_inner_loop_leaves_the_outer_one_when_it_can() {
        // `v5` uses nothing of either loop; `v6` uses the outer loop's counter.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                jump block1(v1)
            block1(v2: i32):
                jump block2(v2)
            block2(v3: i32):
                v5 = imul v0, v0
                v6 = imul v2, v0
                v7 = iadd v5, v6
                v8 = isub v3, v7
                brif v8, block2(v8), block3
            block3:
                v9 = iconst.i32 1
                v10 = isub v2, v9
                brif v10, block1(v10), block4
            block4:
                return v8
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.pure, 4);
        verify(&func);
        assert_eq!((home(&func, 5), home(&func, 6), home(&func, 7)), (0, 1, 1), "{}", func.display());
    }

    #[test]
    fn invariant_check_at_the_top_of_the_header_moves() {
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                jump block1(v1)
            block1(v2: i32):
                trapz v0, user1
                v3 = iconst.i32 1
                v4 = isub v2, v3
                brif v4, block1(v4), block2
            block2:
                return v4
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted { pure: 0, loads: 0, checks: 1, merged: 0, preheaders: 0 });
        verify(&func);
        assert!(holds(&func, 0, Opcode::Trapz), "{}", func.display());
    }

    #[test]
    fn invariant_check_behind_a_store_stays() {
        // Moving the trap would leave the store undone when it fires.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                jump block1(v1)
            block1(v2: i32):
                store notrap v2, v1
                trapz v0, user1
                v3 = iconst.i32 1
                v4 = isub v2, v3
                brif v4, block1(v4), block2
            block2:
                return v4
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn load_in_the_block_the_header_falls_into_moves() {
        // The front end ends a block at every call; what follows the header without a branch runs with it.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                jump block1(v1)
            block1(v2: i32):
                v3 = iconst.i32 1
                jump block2
            block2:
                v4 = load.i32 notrap v0
                v5 = isub v2, v3
                v6 = icmp ult v5, v4
                brif v6, block1(v5), block3
            block3:
                return v5
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.loads, 1);
        verify(&func);
        assert_eq!(home(&func, 4), 0, "{}", func.display());
    }

    /// A counting loop whose header is `{header}` and falls into a second block that holds `{next}`.
    fn counted(header: &str, next: &str) -> String {
        format!(
            "function u0:0(i32, i32) -> i32 system_v {{
                fn0 = u0:1(i32) system_v
            block0(v0: i32, v1: i32):
                jump block1(v1)
            {header}
                jump block2
            block2:
                {next}
                v3 = iconst.i32 1
                v4 = isub v2, v3
                brif v4, block1(v4), block3
            block3:
                return v4
            }}"
        )
    }

    #[test]
    fn load_stays_when_a_store_reaches_it_by_wrapping() {
        // `v9` is `v0 + 0xffff_fff8`, which is `v0 - 8` in 32-bit addresses: eight bytes stored at `v9 + 12` are
        // bytes 4..12 of `v0`, and the load reads bytes 8..12.
        let body = "v8 = iconst.i32 0x7fff_fffc
                v9 = iadd v0, v8
                v10 = iadd v9, v8
                v11 = iconst.i64 0
                store notrap v11, v10+12";
        let mut func = parse(&scan("", body));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.loads, 0, "{}", func.display());
    }

    #[test]
    fn load_stays_when_a_cold_block_of_the_loop_calls() {
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
                fn0 = u0:1(i32) system_v
            block0(v0: i32, v1: i32):
                jump block1(v1)
            block1(v2: i32):
                v3 = load.i32 notrap v0+8
                v4 = icmp ult v2, v3
                brif v4, block2, block3
            block2:
                v5 = iconst.i32 1
                v6 = iadd v2, v5
                brif v6, block1(v6), block4
            block4 cold:
                call fn0(v2)
                jump block1(v6)
            block3:
                return v2
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn load_of_a_loop_entered_by_a_branch_runs_only_on_that_way_in() {
        // With `v1` zero the loop is never entered and `v0` may be no address at all.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                brif v1, block1(v1), block2
            block1(v2: i32):
                v3 = load.i32 v0
                v4 = isub v2, v3
                brif v4, block1(v4), block2
            block2:
                return v1
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted { pure: 0, loads: 1, checks: 0, merged: 0, preheaders: 1 });
        verify(&func);
        assert!(!holds(&func, 0, Opcode::Load), "{}", func.display());
        assert_eq!(home(&func, 3), 3, "{}", func.display());
    }

    #[test]
    fn invariant_check_in_the_body_stays() {
        // With nothing to scan the body never runs and its trap never fires.
        let mut func = parse(&scan("", "trapz v0, user1"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.checks, 0);
        assert!(holds(&func, 2, Opcode::Trapz), "{}", func.display());
    }

    #[test]
    fn invariant_check_behind_a_check_that_changes_stays() {
        // On a turn where both would fire the loop's own check fires first; moved, the other one would.
        let mut func = parse(&counted("block1(v2: i32):\n trapz v2, user2", "trapz v0, user1"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn invariant_checks_keep_their_order() {
        let mut func = parse(&counted("block1(v2: i32):\n trapz v0, user1", "trapnz v1, user2"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.checks, 2);
        verify(&func);
        let moved: Vec<Opcode> = func
            .layout
            .block_insts(Block::from_u32(0))
            .map(|inst| func.dfg.insts[inst].opcode())
            .filter(|opcode| opcode.can_trap())
            .collect();
        assert_eq!(moved, [Opcode::Trapz, Opcode::Trapnz], "{}", func.display());
    }

    #[test]
    fn invariant_check_behind_a_call_stays() {
        // The call may not return, and what it does comes before the trap.
        let mut func = parse(&counted("block1(v2: i32):\n call fn0(v2)", "trapz v0, user1"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn nothing_passes_a_call_in_a_cold_header() {
        // Nothing is taken from a cold block, but what it does still comes first.
        let mut func = parse(&counted("block1(v2: i32) cold:\n call fn0(v2)", "trapz v0, user1"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn nothing_passes_a_check_in_a_cold_header() {
        let mut func = parse(&counted("block1(v2: i32) cold:\n trapz v2, user2", "v5 = load.i32 notrap v0"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn load_that_may_trap_stays_behind_a_store_in_a_cold_header() {
        // The store is at bytes 16..20 of `v1` and the load reads bytes 0..4: only the order of the two matters.
        let mut func = parse(&counted("block1(v2: i32) cold:\n store notrap v2, v1+16", "v5 = load.i32 v1"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn load_behind_a_store_beside_it_moves_when_it_cannot_trap() {
        let mut func = parse(&counted("block1(v2: i32):\n store notrap v2, v1+16", "v5 = load.i32 notrap v1"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.loads, 1);
        verify(&func);
        assert_eq!(home(&func, 5), 0, "{}", func.display());
    }

    #[test]
    fn pure_operation_on_a_side_path_of_the_loop_stays() {
        // Moved, `v5` would be computed on every entry for a turn that may never take that path.
        let mut func = parse(
            "function u0:0(i32, i32) -> i32 system_v {
            block0(v0: i32, v1: i32):
                jump block1(v1)
            block1(v2: i32):
                v3 = iconst.i32 1
                v4 = isub v2, v3
                brif v4, block2, block3(v4)
            block2:
                v5 = imul v0, v0
                v6 = iadd v4, v5
                jump block3(v6)
            block3(v7: i32):
                brif v7, block1(v7), block4
            block4:
                return v7
            }",
        );

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    /// A counting loop whose body is `{body}`; `v3` is the constant 16, defined before the loop.
    fn with_offset(body: &str) -> String {
        format!(
            "function u0:0(i32, i32) -> i32 system_v {{
            block0(v0: i32, v1: i32):
                v3 = iconst.i32 16
                jump block1(v1)
            block1(v2: i32):
                v4 = iadd v0, v3
                {body}
                v5 = iconst.i32 1
                v6 = isub v2, v5
                brif v6, block1(v6), block2
            block2:
                return v6
            }}"
        )
    }

    #[test]
    fn address_only_loads_and_stores_use_stays_beside_them() {
        // `v4` is `v0 + 16` and nothing but an address: the lowering writes it into each access.
        let mut func = parse(&with_offset("v7 = load.i32 notrap v4\n store notrap v2, v4"));

        let hoisted = hoist_parts(&mut func, Parts { loads: false, checks: false, ..Parts::ALL });

        assert_eq!(hoisted, Hoisted::default(), "{}", func.display());
    }

    #[test]
    fn value_plus_a_constant_that_is_also_stored_moves() {
        let mut func = parse(&with_offset("store notrap v4, v2"));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.pure, 1, "{}", func.display());
        verify(&func);
        assert_eq!(home(&func, 4), 0, "{}", func.display());
    }

    /// A loop over `v1` turns with two frame slots: `{header}` is put at the top of the header, `{body}` in the
    /// body, which runs only while the guard passes, and `{side}` on a path of the body that `v0` chooses.
    fn framed(header: &str, body: &str, side: &str) -> String {
        format!(
            "function u0:0(i32, i32) -> i32 system_v {{
                ss0 = explicit_slot 16
                ss1 = explicit_slot 8
                fn0 = u0:1(i32) system_v
            block0(v0: i32, v1: i32):
                v2 = stack_addr.i32 ss0
                store notrap v1, v2+8
                jump block1(v1)
            block1(v3: i32):
                {header}
                brif v3, block2, block5
            block2:
                v4 = stack_addr.i32 ss0
                v5 = load.i32 notrap v4+8
                {body}
                brif v0, block3, block4
            block3:
                {side}
                jump block4
            block4:
                v6 = isub v3, v5
                jump block1(v6)
            block5:
                return v3
            }}"
        )
    }

    #[test]
    fn frame_load_in_the_body_moves_with_an_address_of_its_own() {
        // `v5` runs only when the guard passes, and its address `v4` is computed in the loop: neither matters for
        // bytes of the function's own frame that the loop never writes.
        let mut func = parse(&framed("", "", ""));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted { pure: 0, loads: 1, checks: 0, merged: 0, preheaders: 0 });
        verify(&func);
        assert_eq!(home(&func, 5), 0, "{}", func.display());
        assert_eq!(home(&func, 4), 2, "the loop keeps the address it computed: {}", func.display());
    }

    #[test]
    fn frame_load_moves_with_loads_through_pointers_off() {
        let mut func = parse(&framed("", "", ""));

        let hoisted = hoist_parts(&mut func, Parts { pointer_loads: false, pure: false, ..Parts::ALL });

        assert_eq!(hoisted, Hoisted { pure: 0, loads: 1, checks: 0, merged: 0, preheaders: 0 });
        verify(&func);
        assert_eq!(home(&func, 5), 0, "{}", func.display());
    }

    #[test]
    fn frame_load_in_the_body_stays_with_its_part_off() {
        let mut func = parse(&framed("", "", ""));

        let hoisted = hoist_parts(&mut func, Parts { frame_loads: false, ..Parts::ALL });

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn frame_load_stays_when_the_loop_stores_through_a_pointer() {
        // The slot's address may have been handed out: `v0` may be it.
        let mut func = parse(&framed("", "store notrap v3, v0", ""));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn frame_load_stays_when_the_loop_stores_its_bytes() {
        let mut func = parse(&framed("", "v7 = stack_addr.i32 ss0\n store notrap v3, v7+8", ""));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn frame_load_moves_when_the_loop_stores_to_another_slot() {
        let mut func = parse(&framed("", "v7 = stack_addr.i32 ss1\n store notrap v3, v7", ""));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.loads, 1);
        verify(&func);
        assert_eq!(home(&func, 5), 0, "{}", func.display());
    }

    #[test]
    fn frame_load_stays_when_a_store_to_another_slot_runs_past_its_end() {
        // Eight bytes at offset 4 of the 8-byte `ss1` leave the slot: where they land is not known.
        let mut func = parse(&framed("", "v7 = stack_addr.i32 ss1\n v8 = iconst.i64 0\n store notrap v8, v7+4", ""));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn frame_load_stays_when_the_loop_calls() {
        let mut func = parse(&framed("", "call fn0(v3)", ""));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted, Hoisted::default());
    }

    #[test]
    fn load_past_the_end_of_its_slot_stays() {
        // Bytes 16..20 of the 16-byte `ss0` are not the slot's: the load is treated as one through any pointer.
        let mut func = parse(&framed("", "v7 = load.i32 notrap v4+16", ""));

        let hoisted = hoist(&mut func);

        assert_eq!(hoisted.loads, 1);
        assert_eq!(home(&func, 7), 2, "{}", func.display());
    }

    #[test]
    fn frame_load_on_a_side_path_stays() {
        // Nothing on the path every turn takes reads bytes 0..4.
        let mut func = parse(&framed("", "", "v7 = stack_addr.i32 ss0\n v8 = load.i32 notrap v7"));

        let hoisted = hoist(&mut func);

        assert_eq!((hoisted.loads, hoisted.merged), (1, 0));
        assert_eq!(home(&func, 8), 3, "{}", func.display());
    }

    #[test]
    fn other_loads_of_a_moved_load_s_bytes_become_its_value() {
        // `v5` in the body and `v8` on the side path read what `v10` in the header reads.
        let header = "v9 = stack_addr.i32 ss0+8\n v10 = load.i32 notrap v9";
        let side = "v7 = stack_addr.i32 ss0+4\n v8 = load.i32 notrap v7+4\n v11 = iadd v8, v10";
        let mut func = parse(&framed(header, "", side));

        let hoisted = hoist(&mut func);

        assert_eq!((hoisted.loads, hoisted.merged), (1, 2), "{}", func.display());
        verify(&func);
        let first = func.dfg.resolve_aliases(Value::from_u32(10));
        assert_eq!(func.dfg.resolve_aliases(Value::from_u32(8)), first, "{}", func.display());
        assert_eq!(func.dfg.resolve_aliases(Value::from_u32(5)), first, "{}", func.display());
        assert!(!holds(&func, 2, Opcode::Load) && !holds(&func, 3, Opcode::Load), "{}", func.display());
    }

    #[test]
    fn loads_of_other_bytes_or_another_width_are_not_merged() {
        // Bytes 4..8, the first byte of 8..12 alone, and the same four bytes with other flags.
        let side = "v7 = load.i32 notrap v4+4\n v8 = uload8.i32 notrap v4+8\n v9 = load.i32 notrap aligned v4+8";
        let mut func = parse(&framed("", "", side));

        let hoisted = hoist(&mut func);

        assert_eq!((hoisted.loads, hoisted.merged), (1, 0), "{}", func.display());
        assert_eq!((home(&func, 7), home(&func, 8), home(&func, 9)), (3, 3, 3), "{}", func.display());
    }

    #[test]
    fn loads_stay_apart_with_merging_off() {
        let side = "v7 = stack_addr.i32 ss0\n v8 = load.i32 notrap v7+8";
        let mut func = parse(&framed("", "", side));

        let hoisted = hoist_parts(&mut func, Parts { merge_loads: false, ..Parts::ALL });

        assert_eq!((hoisted.loads, hoisted.merged), (1, 0));
        assert_eq!(home(&func, 8), 3, "{}", func.display());
    }
}
