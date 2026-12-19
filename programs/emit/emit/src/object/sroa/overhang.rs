//! Slots made as long as the widest access that starts inside them.
//!
//! rustc_codegen_cranelift reads a three-byte struct that is passed as one integer with a four-byte load, from a
//! slot of three bytes. Promotion's survey keeps every slot an access reaches outside of. The byte past the end was
//! whatever lay next in the frame, which no program may depend on; with the slot a byte longer it is the slot's
//! own, and the access is inside.

use super::places::{Places, direct_access};
use cranelift_codegen::ir::{Function, StackSlot};
use std::collections::BTreeMap;

/// The most bytes a slot grows by: less than the widest access promotion takes, a 128-bit vector.
const MOST_GROWTH_BYTES: i64 = 15;

/// Grows each slot to the end of every plain access that starts inside it and ends past it. Returns how many slots
/// grew.
pub(super) fn grow(func: &mut Function, places: &Places) -> usize {
    let mut ends: BTreeMap<StackSlot, i64> = BTreeMap::new();
    for &inst in &places.plain {
        let Some(access) = direct_access(func, places, inst) else {
            continue;
        };
        let size = i64::from(func.sized_stack_slots[access.place.slot].size);
        let start = access.place.offset;
        let end = start + access.bytes;
        let overhangs = (0..size).contains(&start) && end > size && end - size <= MOST_GROWTH_BYTES;
        if overhangs {
            let longest = ends.entry(access.place.slot).or_insert(end);
            *longest = (*longest).max(end);
        }
    }
    for (&slot, &end) in &ends {
        func.sized_stack_slots[slot].size = u32::try_from(end).expect("an end a few bytes past a slot's size");
    }
    ends.len()
}
