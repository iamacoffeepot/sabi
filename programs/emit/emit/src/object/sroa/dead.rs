//! Stores to frame slots that nothing can read, removed.
//!
//! A slot that stays in memory (its address goes to a call, or it is indexed by a variable) is still written by
//! plain stores, and some of those writes are never read: a field set again before any read, an iterator stepped
//! one last time before the function returns, a value kept for a call a later step removed. A slot's bytes die
//! with the frame, so nothing reads them after a `return`.
//!
//! The pass is a backward liveness of slot bytes. A plain load through a slot address reads its bytes and a plain
//! store writes them. A slot is *exposed* when any address of it is used in another way (passed to a call, stored,
//! added to a variable, compared): its bytes may then be read through pointers this pass cannot follow, so every
//! call, every load through another address and every other instruction that can read memory reads all of every
//! exposed slot. A slot that is not exposed is read by its own plain loads alone. A store none of whose bytes is
//! live after it is removed; one that is live in part stays whole.
//!
//! Only slots of at most [`MOST_SLOT_BYTES`] bytes are followed, and at most [`MOST_FUNCTION_BYTES`] bytes in one
//! function: a larger buffer keeps every store. A function with a plain access that reaches outside its slot is
//! left as it is.

use super::places::{Direct, Places, direct_access};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{Block, Function, Inst, InstructionData, Opcode, StackSlot, Value, ValueDef};
use std::collections::{BTreeMap, BTreeSet};

/// The longest slot whose stores the pass follows, in bytes.
const MOST_SLOT_BYTES: u32 = 256;

/// The most slot bytes the pass follows in one function.
const MOST_FUNCTION_BYTES: usize = 4096;

/// The bytes one access covers, as the bits `start..end` of a set of slot bytes.
type Span = std::ops::Range<usize>;

fn insert_span(set: &mut [u64], span: Span) {
    for bit in span {
        set[bit / 64] |= 1 << (bit % 64);
    }
}

fn remove_span(set: &mut [u64], span: Span) {
    for bit in span {
        set[bit / 64] &= !(1 << (bit % 64));
    }
}

fn any_in_span(set: &[u64], mut span: Span) -> bool {
    span.any(|bit| set[bit / 64] & (1 << (bit % 64)) != 0)
}

fn insert_all(set: &mut [u64], more: &[u64]) {
    for (word, &more) in set.iter_mut().zip(more) {
        *word |= more;
    }
}

/// What an instruction does to the bytes the pass follows.
#[derive(Clone)]
enum Effect {
    /// Reads these bytes: a plain load.
    Reads(Span),
    /// Writes these bytes: a plain store.
    Writes(Span),
    /// May read every byte of every exposed slot.
    ReadsExposed,
}

/// What one walk of the function found: every instruction that touches a slot's bytes or may, block by block.
struct Found {
    /// The plain accesses through slot addresses, and nothing for each other instruction that can read memory.
    touches: Vec<(Inst, Option<Direct>)>,
    /// Each block's part of `touches`.
    of_block: SecondaryMap<Block, (u32, u32)>,
    /// The slots a plain store writes.
    stored: BTreeSet<StackSlot>,
    exposed: BTreeSet<StackSlot>,
}

/// Removes every plain store to a followed slot that no instruction can read. Returns how many went.
pub(super) fn sweep(func: &mut Function, cfg: &ControlFlowGraph, domtree: &DominatorTree, places: &Places) -> usize {
    let Some(found) = find(func, places) else {
        return 0;
    };

    // The followed slots, each with the first bit of its bytes in a set.
    let mut first: BTreeMap<StackSlot, usize> = BTreeMap::new();
    let mut count = 0;
    for &slot in &found.stored {
        let size = func.sized_stack_slots[slot].size;
        if size <= MOST_SLOT_BYTES && count + size as usize <= MOST_FUNCTION_BYTES {
            first.insert(slot, count);
            count += size as usize;
        }
    }
    if first.is_empty() {
        return 0;
    }
    let words = count.div_ceil(64);
    let mut exposed = vec![0; words];
    for (&slot, &start) in &first {
        if found.exposed.contains(&slot) {
            insert_span(&mut exposed, start..start + func.sized_stack_slots[slot].size as usize);
        }
    }
    let effects: Vec<Option<Effect>> = found
        .touches
        .iter()
        .map(|&(_, access)| {
            let Some(access) = access else {
                return Some(Effect::ReadsExposed);
            };
            let start = first.get(&access.place.slot)? + usize::try_from(access.place.offset).ok()?;
            let span = start..start + usize::try_from(access.bytes).ok()?;
            Some(if access.store {
                Effect::Writes(span)
            } else {
                Effect::Reads(span)
            })
        })
        .collect();
    let effects_of = |block: Block| {
        let (start, end) = found.of_block[block];
        (start as usize..end as usize).rev().filter_map(|at| Some((at, effects[at].as_ref()?)))
    };

    // Per block: the bytes it reads before it writes them, and the bytes it writes. Each set is `words` words at
    // the block's number.
    let blocks = func.dfg.num_blocks();
    let at = |block: Block| block.as_u32() as usize * words..(block.as_u32() as usize + 1) * words;
    let mut read_first = vec![0_u64; blocks * words];
    let mut written = vec![0_u64; blocks * words];
    let order: &[Block] = domtree.cfg_postorder();
    for &block in order {
        for (_, effect) in effects_of(block) {
            match effect {
                Effect::Reads(span) => insert_span(&mut read_first[at(block)], span.clone()),
                Effect::Writes(span) => {
                    remove_span(&mut read_first[at(block)], span.clone());
                    insert_span(&mut written[at(block)], span.clone());
                }
                Effect::ReadsExposed => insert_all(&mut read_first[at(block)], &exposed),
            }
        }
    }

    // The bytes live where each block begins: successors first, until nothing changes.
    let mut live_in = vec![0_u64; blocks * words];
    let live_out = |live_in: &[u64], block: Block, out: &mut [u64]| {
        out.fill(0);
        for successor in cfg.succ_iter(block) {
            insert_all(out, &live_in[at(successor)]);
        }
    };
    let mut out = vec![0_u64; words];
    let mut changed = true;
    while changed {
        changed = false;
        for &block in order {
            live_out(&live_in, block, &mut out);
            for (word, slot) in at(block).enumerate() {
                let live = read_first[slot] | (out[word] & !written[slot]);
                changed |= live_in[slot] != live;
                live_in[slot] = live;
            }
        }
    }

    let mut dead: Vec<Inst> = Vec::new();
    for &block in order {
        live_out(&live_in, block, &mut out);
        for (touch, effect) in effects_of(block) {
            match effect {
                Effect::Reads(span) => insert_span(&mut out, span.clone()),
                Effect::Writes(span) => {
                    if any_in_span(&out, span.clone()) {
                        remove_span(&mut out, span.clone());
                    } else {
                        dead.push(found.touches[touch].0);
                    }
                }
                Effect::ReadsExposed => insert_all(&mut out, &exposed),
            }
        }
    }
    remove(func, places, &dead);
    dead.len()
}

/// Walks the function once. Nothing when no slot has a plain store, or when a plain access reaches outside its
/// slot, which reads or writes bytes this pass has no name for.
fn find(func: &Function, places: &Places) -> Option<Found> {
    if places.is_empty() {
        return None;
    }
    let mut found = Found {
        touches: Vec::new(),
        of_block: SecondaryMap::with_capacity(func.dfg.num_blocks()),
        stored: BTreeSet::new(),
        exposed: BTreeSet::new(),
    };
    for block in func.layout.blocks() {
        let start = found.touches.len();
        for inst in func.layout.block_insts(block) {
            let access = direct_access(func, places, inst);
            expose(func, places, inst, access.is_some(), &mut found.exposed);
            if let Some(access) = access {
                if !access.inside(func) {
                    return None;
                }
                if access.store {
                    found.stored.insert(access.place.slot);
                }
                found.touches.push((inst, Some(access)));
                continue;
            }
            let opcode = func.dfg.insts[inst].opcode();
            if opcode.can_load() || opcode.is_call() || opcode.other_side_effects() {
                found.touches.push((inst, None));
            }
        }
        let end = found.touches.len();
        found.of_block[block] = (u32::try_from(start).ok()?, u32::try_from(end).ok()?);
    }
    (!found.stored.is_empty()).then_some(found)
}

/// Adds the slots an instruction exposes: each one an address of which is an operand in any way but these three.
/// The address a plain load or store goes through; the operand of an `iadd` that is itself a slot address; and an
/// argument to a block parameter that holds the same place.
fn expose(func: &Function, places: &Places, inst: Inst, direct: bool, exposed: &mut BTreeSet<StackSlot>) {
    let data = func.dfg.insts[inst];
    let (address, stored_value) = match data {
        InstructionData::Binary { opcode: Opcode::Iadd, .. } => {
            if places.of(func, func.dfg.first_result(inst)).is_some() {
                return;
            }
            (None, None)
        }
        InstructionData::Load { arg, .. } if direct => (Some(arg), None),
        InstructionData::Store { args: [value, address], .. } if direct => (Some(address), Some(value)),
        _ => (None, None),
    };
    for &operand in func.dfg.inst_args(inst) {
        let through = Some(operand) == address && Some(operand) != stored_value;
        if !through && let Some(place) = places.of(func, operand) {
            exposed.insert(place.slot);
        }
    }
    for call in data.branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables) {
        let parameters = func.dfg.block_params(call.block(&func.dfg.value_lists));
        for (argument, &parameter) in call.args(&func.dfg.value_lists).zip(parameters) {
            let Some(place) = argument.as_value().and_then(|value| places.of(func, value)) else {
                continue;
            };
            if places.of(func, parameter) != Some(place) {
                exposed.insert(place.slot);
            }
        }
    }
}

/// Takes the dead stores out, and then each address computation that only they used.
fn remove(func: &mut Function, places: &Places, dead: &[Inst]) {
    if dead.is_empty() {
        return;
    }
    let mut uses: SecondaryMap<Value, u32> = SecondaryMap::with_capacity(func.dfg.num_values());
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            for value in func.dfg.inst_values(inst) {
                uses[func.dfg.resolve_aliases(value)] += 1;
            }
        }
    }
    for &store in dead {
        let InstructionData::Store { args: [value, address], .. } = func.dfg.insts[store] else {
            unreachable!("a dead store is a store")
        };
        func.layout.remove_inst(store);
        uses[func.dfg.resolve_aliases(value)] -= 1;
        let mut unused = func.dfg.resolve_aliases(address);
        loop {
            uses[unused] -= 1;
            if uses[unused] > 0 || places.of(func, unused).is_none() {
                break;
            }
            let ValueDef::Result(maker, _) = func.dfg.value_def(unused) else {
                break;
            };
            let base = match func.dfg.insts[maker] {
                InstructionData::StackAddr { .. } => None,
                InstructionData::Binary { opcode: Opcode::Iadd, args } => args
                    .into_iter()
                    .map(|arg| func.dfg.resolve_aliases(arg))
                    .find(|&arg| places.of(func, arg).is_some()),
                _ => break,
            };
            func.layout.remove_inst(maker);
            let Some(base) = base else {
                break;
            };
            // The constant the sum added stays: the mid-end's own sweep takes it when nothing else uses it.
            unused = base;
        }
    }
}
