//! The runs among the stores that wait together: which of them write adjacent bytes from sources of one kind, and
//! the pieces each run is cut into again.

use super::{Read, Source, Uses, Waiting};
use crate::object::hoist::Location;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{Function, Inst, InstructionData, MemFlagsData, Opcode, TrapCode, Type, Value, types};

/// The pieces a run is cut into, widest first, each with its size in bytes.
const PIECES: [(Type, i64); 4] = [(types::I64, 8), (types::I32, 4), (types::I16, 2), (types::I8, 1)];

/// An address as an instruction names it: a value and a constant offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Address {
    pub(super) base: Value,
    pub(super) offset: i32,
}

/// What one piece stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stored {
    /// A constant, extended by its sign from the piece's width.
    Constant(i64),
    /// What a load of the piece's type reads there.
    Loaded(Address),
    /// A value of the piece's type, whole.
    Whole(Value),
}

/// What the stores of a run have in common.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Constants,
    Copies,
    Split,
}

/// One wide store of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Piece {
    pub(super) ty: Type,
    pub(super) to: Address,
    pub(super) stored: Stored,
}

/// A run of adjacent stores, and what it is rewritten as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::object) struct Run {
    pub(super) kind: Kind,
    /// The stores the run replaces. The pieces are stored before the last of them.
    pub(super) stores: Vec<Inst>,
    /// The loads a run of copies replaces, of which no other run has any. The pieces are loaded before the last
    /// of them.
    pub(super) loads: Vec<Inst>,
    pub(super) pieces: Vec<Piece>,
    /// Whether and how the wide stores, and the wide loads, may trap.
    pub(super) store_trap: Option<TrapCode>,
    pub(super) load_trap: Option<TrapCode>,
}

impl Run {
    pub(super) fn stores_saved(&self) -> usize {
        self.stores.len() - self.pieces.len()
    }

    pub(super) fn store_flags(&self) -> MemFlagsData {
        MemFlagsData::new().with_trap_code(self.store_trap)
    }

    pub(super) fn load_flags(&self) -> MemFlagsData {
        MemFlagsData::new().with_trap_code(self.load_trap)
    }
}

/// A store that waits, with where its bytes start from the base.
struct Member {
    store: Waiting,
    start: i64,
    /// The store's place among those that waited with it, which are in the block's order.
    place: usize,
}

impl Member {
    fn end(&self) -> i64 {
        self.start + self.store.location.bytes()
    }

    /// Whether `next` goes on where this one ends, from a source of the same kind that goes on too.
    fn followed_by(&self, next: &Member) -> bool {
        let adjacent = self.store.location.same_base(&next.store.location) && self.end() == next.start;
        let sources_go_on = match (&self.store.source, &next.store.source) {
            (Source::Constant(_), Source::Constant(_)) => true,
            (Source::Loaded(read), Source::Loaded(next_read)) => {
                let starts = read.location.start().zip(next_read.location.start());
                let same_base = read.location.same_base(&next_read.location);
                same_base && starts.is_some_and(|(start, next_start)| start + read.location.bytes() == next_start)
            }
            (Source::Part { whole, skipped }, Source::Part { whole: next_whole, skipped: next_skipped }) => {
                whole == next_whole && i64::from(*skipped) + self.store.location.bytes() == i64::from(*next_skipped)
            }
            _ => false,
        };
        adjacent && sources_go_on
    }
}

/// Adds to `found` every run among `waiting`, which is in the block's order, that comes out as fewer stores.
/// `unchanged` says whether nothing between two places of the block may change what the given loads read.
pub(super) fn among(
    func: &Function,
    waiting: Vec<Waiting>,
    unchanged: &dyn Fn(usize, usize, &[&Location]) -> bool,
    found: &mut Vec<Run>,
) {
    let placed = waiting.into_iter().enumerate().filter_map(|(place, store)| {
        let start = store.location.start()?;
        Some(Member { store, start, place })
    });
    let mut members: Vec<Member> = placed.collect();
    // By base in the order the bases first came, then by start: the members of a run are then side by side. The
    // sort is stable and the bases are few, so each member is compared with the first of each base before it.
    let mut bases: Vec<Location> = Vec::new();
    let mut base_of = |location: &Location| match bases.iter().position(|base| base.same_base(location)) {
        Some(at) => at,
        None => {
            bases.push(location.clone());
            bases.len() - 1
        }
    };
    let keys: Vec<usize> = members.iter().map(|member| base_of(&member.store.location)).collect();
    let mut order: Vec<usize> = (0..members.len()).collect();
    order.sort_by_key(|&at| (keys[at], members[at].start));
    let mut sorted: Vec<Option<Member>> = members.drain(..).map(Some).collect();
    let members: Vec<Member> = order.into_iter().filter_map(|at| sorted[at].take()).collect();

    let mut from = 0;
    while from < members.len() {
        let mut to = from + 1;
        while to < members.len() && members[to - 1].followed_by(&members[to]) {
            to += 1;
        }
        if let Some(run) = run(func, &members[from..to], unchanged) {
            found.push(run);
        }
        from = to;
    }
}

/// The run the members make, each going on where the one before ends, when it comes out as fewer stores and can
/// be written.
fn run(func: &Function, members: &[Member], unchanged: &dyn Fn(usize, usize, &[&Location]) -> bool) -> Option<Run> {
    let first = members.first()?;
    let bytes = members.last()?.end() - first.start;
    let cut = cut(bytes);
    if cut.len() >= members.len() {
        return None;
    }

    let (kind, reads) = match &first.store.source {
        Source::Constant(_) => (Kind::Constants, Vec::new()),
        Source::Loaded(_) => (Kind::Copies, reads_of(members)),
        Source::Part { whole, skipped } => {
            // Every byte of the value, from its lowest: the one piece is then the value itself.
            let covered = *skipped == 0 && bytes == i64::from(func.dfg.value_type(*whole).bytes());
            if !covered {
                return None;
            }
            (Kind::Split, Vec::new())
        }
    };
    if let (Some(earliest), Some(latest)) =
        (reads.iter().map(|read| read.order).min(), reads.iter().map(|read| read.order).max())
    {
        let read: Vec<&Location> = reads.iter().map(|read| &read.location).collect();
        if !unchanged(earliest, latest, &read) {
            return None;
        }
    }

    let store_trap = one_trap_code(func, members.iter().map(|member| member.store.inst))?;
    let load_trap = one_trap_code(func, reads.iter().map(|read| read.inst))?;
    let pieces: Option<Vec<Piece>> = cut.into_iter().map(|(offset, ty)| piece(func, members, offset, ty)).collect();

    // In the block's order, so that the last is where the pieces go.
    let mut stores: Vec<&Member> = members.iter().collect();
    stores.sort_by_key(|member| member.place);
    let stores = stores.into_iter().map(|member| member.store.inst).collect();
    let mut loads: Vec<&Read> = reads;
    loads.sort_by_key(|read| read.order);
    let loads = loads.into_iter().map(|read| read.inst).collect();
    Some(Run { kind, stores, loads, pieces: pieces?, store_trap, load_trap })
}

/// The loads the members store, one a member.
fn reads_of(members: &[Member]) -> Vec<&Read> {
    let mut reads = Vec::new();
    for member in members {
        if let Source::Loaded(read) = &member.store.source {
            reads.push(read);
        }
    }
    reads
}

/// The loads of the runs that have a use which is not a store of one of the runs: such a load would stay.
pub(super) fn loads_used_elsewhere(func: &Function, uses: &mut Uses, runs: &[Run]) -> Vec<Value> {
    let mut stored_by_runs: SecondaryMap<Value, u32> = SecondaryMap::new();
    let results = || runs.iter().flat_map(|run| &run.loads).map(|&load| func.dfg.first_result(load));
    for result in results() {
        stored_by_runs[result] += 1;
    }
    results().filter(|&result| uses.of(func, result) != stored_by_runs[result]).collect()
}

/// The offset and type of each piece of `bytes` bytes, in order, covering every byte once: as many of the widest as
/// fit, then the next.
fn cut(bytes: i64) -> Vec<(i64, Type)> {
    let mut cut = Vec::new();
    let mut offset = 0;
    for (piece, size) in PIECES {
        while bytes - offset >= size {
            cut.push((offset, piece));
            offset += size;
        }
    }
    cut
}

/// The trap code the accesses share. `None` when two of them differ; `Some(None)` when none traps, or there is
/// no access.
fn one_trap_code(func: &Function, mut accesses: impl Iterator<Item = Inst>) -> Option<Option<TrapCode>> {
    let code = |inst: Inst| match func.dfg.insts[inst] {
        InstructionData::Load { flags, .. } | InstructionData::Store { flags, .. } => {
            func.dfg.mem_flags[flags].trap_code()
        }
        _ => None,
    };
    let Some(first) = accesses.next().map(code) else {
        return Some(None);
    };
    accesses.all(|inst| code(inst) == first).then_some(first)
}

/// The piece of type `ty` that starts `offset` bytes into the run.
fn piece(func: &Function, members: &[Member], offset: i64, ty: Type) -> Option<Piece> {
    let start = members.first()?.start + offset;
    let holder = members.iter().find(|member| member.start <= start && start < member.end())?;
    let into = start - holder.start;
    let to = address_in(func, holder.store.inst, into)?;
    let stored = match &holder.store.source {
        Source::Loaded(read) => Stored::Loaded(address_in(func, read.inst, into)?),
        Source::Part { whole, .. } => {
            let whole_piece = offset == 0 && func.dfg.value_type(*whole) == ty;
            if !whole_piece {
                return None;
            }
            Stored::Whole(*whole)
        }
        Source::Constant(_) => {
            let bytes = i64::from(ty.bytes());
            let mut bits = 0_u64;
            for at in 0..bytes {
                bits |= u64::from(constant_byte(members, start + at)?) << (8 * at);
            }
            let unused = u64::BITS - ty.bits();
            Stored::Constant((bits << unused).cast_signed() >> unused)
        }
    };
    Some(Piece { ty, to, stored })
}

/// The byte a run of constants writes at `place` from the base: the least significant byte of a constant is the
/// first in memory.
fn constant_byte(members: &[Member], place: i64) -> Option<u8> {
    let holder = members.iter().find(|member| member.start <= place && place < member.end())?;
    let Source::Constant(bits) = holder.store.source else {
        return None;
    };
    let shifted = bits >> (8 * (place - holder.start));
    Some((shifted & 0xff) as u8)
}

/// The address `into` bytes past where the load or store `access` reads or writes, by that instruction's own
/// address value. `None` when the offset does not fit an instruction.
fn address_in(func: &Function, access: Inst, into: i64) -> Option<Address> {
    let (base, offset) = match func.dfg.insts[access] {
        InstructionData::Load { opcode: Opcode::Load, arg, offset, .. } => (arg, offset),
        InstructionData::Store { opcode: Opcode::Store, args, offset, .. } => (args[1], offset),
        _ => return None,
    };
    let offset = i64::from(i32::from(offset)).checked_add(into)?;
    Some(Address { base, offset: i32::try_from(offset).ok()? })
}
