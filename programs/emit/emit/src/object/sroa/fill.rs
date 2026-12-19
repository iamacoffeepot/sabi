//! A `memset` of a few constant bytes over a frame slot, written as plain stores.
//!
//! `[0; 4]` and a zeroed `MaybeUninit` reach Cranelift as a call of `memset` with the slot's address, and a call
//! that takes a slot's address keeps the slot in memory. The stores that replace it are cut where the slot's other
//! accesses begin and end, so that promotion finds each field written whole and joins nothing.

use super::places::{Place, Places, constant_byte, constant_count, direct_access};
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::{Function, Inst, InstBuilder, MemFlagsData, StackSlot, Type, types};
use std::collections::{BTreeMap, BTreeSet};

/// The most bytes of a fill that is written as stores: what promotion takes of a `memcpy`.
const MOST_FILL_BYTES: i64 = 64;

/// The most stores one fill is written as.
const MOST_STORES: usize = 16;

/// One fill the pass rewrites.
struct Fill {
    call: Inst,
    to: Place,
    bytes: i64,
    byte: u8,
}

/// Writes every `memset` of a constant byte over a constant count of bytes of a slot as stores. Returns how many
/// calls went.
pub(super) fn spell(func: &mut Function, places: &Places) -> usize {
    let Some(address_type) = places.address_type else {
        return 0;
    };
    let fills = fills(func, places);
    if fills.is_empty() {
        return 0;
    }
    let cuts = cuts(func, places, &fills);

    let mut spelt = 0;
    for fill in fills {
        let Some(stores) = stores(&fill, &cuts[&fill.to.slot]) else {
            continue;
        };
        let &[to, _, _] = func.dfg.inst_args(fill.call) else {
            unreachable!("a fill has three arguments")
        };
        let mut cursor = FuncCursor::new(func).at_inst(fill.call);
        for (offset, ty) in stores {
            let offset = i32::try_from(offset).expect("an offset inside a frame slot");
            let address = cursor.ins().stack_addr(address_type, fill.to.slot, offset);
            let value = cursor.ins().iconst(ty, repeated(fill.byte, ty));
            cursor.ins().store(MemFlagsData::new().with_notrap(), value, address, 0);
        }
        // `memset` returns the address it was given.
        let results: Vec<_> = func.dfg.inst_results(fill.call).to_vec();
        func.dfg.clear_results(fill.call);
        for result in results {
            func.dfg.change_to_alias(result, to);
        }
        func.layout.remove_inst(fill.call);
        spelt += 1;
    }
    spelt
}

/// The calls of `memset` the pass can write as stores, in layout order.
fn fills(func: &Function, places: &Places) -> Vec<Fill> {
    let mut fills = Vec::new();
    for &inst in &places.fills {
        let &[to, byte, count] = func.dfg.inst_args(inst) else {
            continue;
        };
        let Some(to) = places.of(func, to) else {
            continue;
        };
        let size = i64::from(func.sized_stack_slots[to.slot].size);
        let bytes = constant_count(func, count)
            .filter(|&bytes| (0..=MOST_FILL_BYTES).contains(&bytes) && to.offset + bytes <= size);
        // `memset` fills with its second argument cut to a byte.
        if let (Some(bytes), Some(byte)) = (bytes, constant_byte(func, byte)) {
            fills.push(Fill { call: inst, to, bytes, byte });
        }
    }
    fills
}

/// Where the plain accesses of each filled slot begin and end.
fn cuts(func: &Function, places: &Places, fills: &[Fill]) -> BTreeMap<StackSlot, BTreeSet<i64>> {
    let mut cuts: BTreeMap<StackSlot, BTreeSet<i64>> =
        fills.iter().map(|fill| (fill.to.slot, BTreeSet::new())).collect();
    for &inst in &places.plain {
        if let Some(access) = direct_access(func, places, inst)
            && let Some(cuts) = cuts.get_mut(&access.place.slot)
        {
            cuts.insert(access.place.offset);
            cuts.insert(access.place.offset + access.bytes);
        }
    }
    cuts
}

/// The stores that write a fill, as offsets in the slot and integer types: each stretch between two cuts in the
/// widest stores that fit it, eight bytes at most. Nothing when the fill would take too many.
fn stores(fill: &Fill, cuts: &BTreeSet<i64>) -> Option<Vec<(i64, Type)>> {
    let end = fill.to.offset + fill.bytes;
    let mut stores = Vec::new();
    let mut at = fill.to.offset;
    while at < end {
        let stretch_end = cuts.range(at + 1..end).next().copied().unwrap_or(end);
        while at < stretch_end {
            let ty = [types::I64, types::I32, types::I16, types::I8]
                .into_iter()
                .find(|ty| i64::from(ty.bytes()) <= stretch_end - at)
                .expect("a stretch has a byte");
            stores.push((at, ty));
            at += i64::from(ty.bytes());
        }
    }
    (stores.len() <= MOST_STORES).then_some(stores)
}

/// The byte in every byte of an integer of the type, as its bits.
fn repeated(byte: u8, ty: Type) -> i64 {
    let every = u64::from_le_bytes([byte; 8]);
    let unused = 64 - ty.bits();
    ((every << unused) >> unused) as i64
}
