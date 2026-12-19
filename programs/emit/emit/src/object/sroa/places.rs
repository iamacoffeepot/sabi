//! Which values hold the address of a byte of a frame slot.
//!
//! A value holds a [`Place`] when it is a `stack_addr`, an `iadd` of such a value and a constant that stays inside
//! the slot, or a block parameter that every edge passes one same place. The parameters are found optimistically:
//! each starts as unsettled and is lowered only by an edge that passes something else, so a parameter that an edge
//! of its own loop passes back to it (the pointer to an iterator a loop steps) still holds the place the loop was
//! entered with. Promotion's own survey takes a parameter only when every edge passes an address it already knows,
//! which no edge of a cycle does.

use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{
    ExternalName, Function, Inst, InstructionData, LibCall, Opcode, StackSlot, Type, Value, ValueDef,
};
use std::collections::BTreeMap;

/// How many constant operations a constant offset is followed through: as many as promotion's survey follows.
const CONSTANT_DEPTH: usize = 4;

/// How many times the function's sums and branches are swept for the values a slot address can reach. One sweep
/// follows every chain that runs the way the blocks are laid out; each further one follows a chain one step back.
const REACH_SWEEPS: usize = 8;

/// A byte of a slot: what a slot address points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Place {
    pub(super) slot: StackSlot,
    pub(super) offset: i64,
}

/// What is known of a value while the places are found. It only ever goes down this list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Known {
    /// A sum or a parameter no operand of which has said anything yet.
    Unsettled,
    At(Place),
    /// Not a slot address, or not one same address on every way here.
    Other,
}

/// Something whose value follows from other values.
#[derive(Debug, Clone, Copy)]
enum Follower {
    /// An `iadd` of a constant: this instruction, its other operand and the constant.
    Sum { inst: Inst, base: Value, delta: i64 },
    /// A block parameter, with the place in `Finder::incoming` of what the edges pass it.
    Parameter { parameter: Value, edges: usize },
}

/// The slot addresses of one function.
pub(super) struct Places {
    held: BTreeMap<Value, Place>,
    /// Whether each value is a key of `held`: the test nearly every operand fails, without a search of the map.
    holds: SecondaryMap<Value, bool>,
    /// The type of a slot address: a `stack_addr`'s result.
    pub(super) address_type: Option<Type>,
    /// The block parameters that hold a place, in the order the branches first pass them something: emptied by the
    /// rewrite that takes them out.
    pub(super) parameters: Vec<(Value, Place)>,
    /// Every plain `load` and `store` of the function, through a slot address or not, in layout order.
    pub(super) plain: Vec<Inst>,
    /// Every call of the library's `memset`, in layout order.
    pub(super) fills: Vec<Inst>,
}

impl Places {
    /// The place the value holds, when it holds one.
    pub(super) fn of(&self, func: &Function, value: Value) -> Option<Place> {
        let value = func.dfg.resolve_aliases(value);
        if !self.holds[value] {
            return None;
        }
        self.held.get(&value).copied()
    }

    /// Records a `stack_addr` a rewrite wrote after the places were found.
    pub(super) fn found(&mut self, address: Value, place: Place) {
        self.held.insert(address, place);
        self.holds[address] = true;
    }

    /// Whether the function has no slot address at all.
    pub(super) fn is_empty(&self) -> bool {
        self.address_type.is_none()
    }
}

struct Finder<'func> {
    func: &'func Function,
    /// What is known of each value a slot address can reach: any other value is [`Known::Other`].
    known: BTreeMap<Value, Known>,
    followers: Vec<Follower>,
    /// For each parameter follower, what each edge into its block passes it: nothing for a result of the edge's
    /// own `try_call`.
    incoming: Vec<Vec<Option<Value>>>,
    /// The followers to work out again when a value is lowered.
    dependents: BTreeMap<Value, Vec<usize>>,
    plain: Vec<Inst>,
    fills: Vec<Inst>,
}

/// Finds the slot addresses of the function.
pub(super) fn places(func: &Function) -> Places {
    let mut found = Places {
        held: BTreeMap::new(),
        holds: SecondaryMap::new(),
        address_type: None,
        parameters: Vec::new(),
        plain: Vec::new(),
        fills: Vec::new(),
    };
    let Some(address_type) = address_type(func) else {
        return found;
    };
    found.address_type = Some(address_type);

    let mut finder = Finder {
        func,
        known: BTreeMap::new(),
        followers: Vec::new(),
        incoming: Vec::new(),
        dependents: BTreeMap::new(),
        plain: Vec::new(),
        fills: Vec::new(),
    };
    finder.collect(address_type);
    finder.settle();

    let Finder { known, followers, plain, fills, .. } = finder;
    found.plain = plain;
    found.fills = fills;
    found.holds.resize(func.dfg.num_values());
    for (value, known) in known {
        if let Known::At(place) = known {
            found.found(value, place);
        }
    }
    for follower in followers {
        if let Follower::Parameter { parameter, .. } = follower
            && let Some(&place) = found.held.get(&parameter)
        {
            found.parameters.push((parameter, place));
        }
    }
    found
}

/// The type of the function's first `stack_addr`: every one has the target's pointer type.
fn address_type(func: &Function) -> Option<Type> {
    let mut instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
    instructions.find_map(|inst| match func.dfg.insts[inst] {
        InstructionData::StackAddr { .. } => Some(func.dfg.value_type(func.dfg.first_result(inst))),
        _ => None,
    })
}

impl Finder<'_> {
    /// Records every `stack_addr` as its place, and as unsettled every sum and parameter a slot address can reach
    /// at all: few values are, and only those get a follower.
    fn collect(&mut self, address_type: Type) {
        let func = self.func;
        let mut reached: SecondaryMap<Value, bool> = SecondaryMap::with_capacity(func.dfg.num_values());
        let mut sums: Vec<Inst> = Vec::new();
        let mut branches: Vec<Inst> = Vec::new();
        for block in func.layout.blocks() {
            for inst in func.layout.block_insts(block) {
                match func.dfg.insts[inst] {
                    InstructionData::StackAddr { stack_slot, offset, .. } => {
                        let result = func.dfg.first_result(inst);
                        self.known.insert(result, Known::At(Place { slot: stack_slot, offset: i64::from(offset) }));
                        reached[result] = true;
                    }
                    InstructionData::Binary { opcode: Opcode::Iadd, .. } => {
                        if func.dfg.value_type(func.dfg.first_result(inst)) == address_type {
                            sums.push(inst);
                        }
                    }
                    InstructionData::Load { opcode: Opcode::Load, .. }
                    | InstructionData::Store { opcode: Opcode::Store, .. } => self.plain.push(inst),
                    InstructionData::Call { opcode: Opcode::Call, func_ref, .. }
                        if func.dfg.ext_funcs[func_ref].name == ExternalName::LibCall(LibCall::Memset) =>
                    {
                        self.fills.push(inst);
                    }
                    _ => {}
                }
            }
            if let Some(last) = func.layout.last_inst(block)
                && edges(func, last).next().is_some()
            {
                branches.push(last);
            }
        }

        // A value a sweep misses is never called a slot address, which is the safe answer, so the sweeps may stop
        // early on a chain longer than any real function has.
        for _ in 0..REACH_SWEEPS {
            let mut grew = false;
            for &inst in &sums {
                let result = func.dfg.first_result(inst);
                let from_reached = func.dfg.inst_args(inst).iter().any(|&arg| reached[func.dfg.resolve_aliases(arg)]);
                if !reached[result] && from_reached {
                    reached[result] = true;
                    grew = true;
                }
            }
            for &branch in &branches {
                for (parameter, passed) in edges(func, branch) {
                    if !reached[parameter] && passed.is_some_and(|passed| reached[passed]) {
                        reached[parameter] = true;
                        grew = true;
                    }
                }
            }
            if !grew {
                break;
            }
        }

        for inst in sums {
            let result = func.dfg.first_result(inst);
            if !reached[result] {
                continue;
            }
            let &[one, other] = func.dfg.inst_args(inst) else {
                unreachable!("an `iadd` has two operands")
            };
            let one = func.dfg.resolve_aliases(one);
            let other = func.dfg.resolve_aliases(other);
            let sum = [(one, other), (other, one)]
                .into_iter()
                .filter(|&(base, _)| reached[base])
                .find_map(|(base, delta)| Some((base, constant(func, delta, CONSTANT_DEPTH)?)));
            if let Some((base, delta)) = sum {
                self.dependents.entry(base).or_default().push(self.followers.len());
                self.followers.push(Follower::Sum { inst, base, delta });
                self.known.insert(result, Known::Unsettled);
            }
        }

        // What every edge passes each reached parameter: all of its edges, whatever they pass.
        let mut parameters: BTreeMap<Value, usize> = BTreeMap::new();
        for branch in branches {
            for (parameter, passed) in edges(func, branch) {
                if !reached[parameter] || func.dfg.value_type(parameter) != address_type {
                    continue;
                }
                let follower = *parameters.entry(parameter).or_insert_with(|| {
                    self.followers.push(Follower::Parameter { parameter, edges: self.incoming.len() });
                    self.incoming.push(Vec::new());
                    self.known.insert(parameter, Known::Unsettled);
                    self.followers.len() - 1
                });
                let Follower::Parameter { edges, .. } = self.followers[follower] else {
                    unreachable!("a parameter's follower is a parameter")
                };
                self.incoming[edges].push(passed);
                if let Some(passed) = passed {
                    self.dependents.entry(passed).or_default().push(follower);
                }
            }
        }
    }

    /// Works every follower out until none changes. A value is lowered at most twice, so this ends.
    fn settle(&mut self) {
        let mut queue: Vec<usize> = (0..self.followers.len()).rev().collect();
        let mut queued = vec![true; self.followers.len()];
        while let Some(follower) = queue.pop() {
            queued[follower] = false;
            let (value, now) = match self.followers[follower] {
                Follower::Sum { inst, base, delta } => (self.func.dfg.first_result(inst), self.sum(base, delta)),
                Follower::Parameter { parameter, edges } => (parameter, self.joined(parameter, edges)),
            };
            if self.known(value) == now {
                continue;
            }
            self.known.insert(value, now);
            for &dependent in self.dependents.get(&value).map_or(&[][..], Vec::as_slice) {
                if !queued[dependent] {
                    queued[dependent] = true;
                    queue.push(dependent);
                }
            }
        }
    }

    fn known(&self, value: Value) -> Known {
        self.known.get(&value).copied().unwrap_or(Known::Other)
    }

    /// A place and a constant: a place of the same slot when the constant is not negative and the sum stays inside
    /// the slot, one past its end included, as promotion's survey has it.
    fn sum(&self, base: Value, delta: i64) -> Known {
        match self.known(base) {
            Known::Unsettled => Known::Unsettled,
            Known::Other => Known::Other,
            Known::At(place) => {
                let size = i64::from(self.func.sized_stack_slots[place.slot].size);
                let offset = place.offset.checked_add(delta).filter(|&offset| delta >= 0 && offset <= size);
                offset.map_or(Known::Other, |offset| Known::At(Place { slot: place.slot, offset }))
            }
        }
    }

    /// What the edges pass a parameter: one place when every edge that has settled passes it, the parameter itself
    /// counting for nothing.
    fn joined(&self, parameter: Value, edges: usize) -> Known {
        let mut joined = Known::Unsettled;
        for &passed in &self.incoming[edges] {
            let Some(passed) = passed else {
                return Known::Other;
            };
            if passed == parameter {
                continue;
            }
            joined = match (joined, self.known(passed)) {
                (_, Known::Other) => return Known::Other,
                (known, Known::Unsettled) => known,
                (Known::Unsettled, at) => at,
                (Known::At(one), Known::At(other)) if one == other => joined,
                _ => return Known::Other,
            };
        }
        joined
    }
}

/// Each block parameter a branch passes something, with the value passed: nothing for a result of the branch's own
/// `try_call`.
fn edges(func: &Function, branch: Inst) -> impl Iterator<Item = (Value, Option<Value>)> + use<'_> {
    let destinations = func.dfg.insts[branch].branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables);
    destinations.iter().flat_map(move |call| {
        let parameters = func.dfg.block_params(call.block(&func.dfg.value_lists));
        let passed = call.args(&func.dfg.value_lists).map(|argument| argument.as_value());
        parameters
            .iter()
            .copied()
            .zip(passed)
            .map(|(parameter, passed)| (parameter, passed.map(|value| func.dfg.resolve_aliases(value))))
    })
}

/// The constant an integer value is: an `iconst`, or an `iadd`, `imul` or `ishl` of constants, which is how a
/// constant array index reaches an address.
pub(super) fn constant(func: &Function, value: Value, depth: usize) -> Option<i64> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
        InstructionData::Binary { opcode, args } if depth > 0 => {
            let one = constant(func, args[0], depth - 1)?;
            let other = constant(func, args[1], depth - 1)?;
            match opcode {
                Opcode::Iadd => one.checked_add(other),
                Opcode::Imul => one.checked_mul(other),
                Opcode::Ishl => u32::try_from(other).ok().and_then(|by| one.checked_shl(by)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The constant a count of bytes is, through the same operations as an offset.
pub(super) fn constant_count(func: &Function, value: Value) -> Option<i64> {
    constant(func, value, CONSTANT_DEPTH)
}

/// The low byte of a constant, as rustc_codegen_cranelift hands `memset` the byte to fill with: an `iconst`, or a
/// `uextend` or `sextend` of one, neither of which changes the low byte.
pub(super) fn constant_byte(func: &Function, value: Value) -> Option<u8> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits() as u8),
        InstructionData::Unary { opcode: Opcode::Uextend | Opcode::Sextend, arg } => constant_byte(func, arg),
        _ => None,
    }
}

/// The place a plain `load` or `store` reads or writes, its width in bytes and whether it is a store: nothing for
/// any other instruction, or when the address is no place.
pub(super) fn direct_access(func: &Function, places: &Places, inst: Inst) -> Option<Direct> {
    let (address, offset, ty, store) = match func.dfg.insts[inst] {
        InstructionData::Load { opcode: Opcode::Load, arg, offset, .. } => {
            (arg, offset, func.dfg.value_type(func.dfg.first_result(inst)), false)
        }
        InstructionData::Store { opcode: Opcode::Store, args: [value, address], offset, .. } => {
            (address, offset, func.dfg.value_type(value), true)
        }
        _ => return None,
    };
    let base = places.of(func, address)?;
    let place = Place { slot: base.slot, offset: base.offset + i64::from(offset) };
    Some(Direct { place, bytes: i64::from(ty.bytes()), store })
}

/// One plain load or store through a slot address.
#[derive(Debug, Clone, Copy)]
pub(super) struct Direct {
    pub(super) place: Place,
    pub(super) bytes: i64,
    pub(super) store: bool,
}

impl Direct {
    /// Whether every byte of the access is a byte of its slot.
    pub(super) fn inside(&self, func: &Function) -> bool {
        let size = i64::from(func.sized_stack_slots[self.place.slot].size);
        self.place.offset >= 0 && self.place.offset + self.bytes <= size
    }
}
