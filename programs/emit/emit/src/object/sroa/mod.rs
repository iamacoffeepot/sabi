//! Field-level splitting of the frame slots promotion leaves in memory, and removal of stores nothing reads.
//!
//! `promote/` already turns a slot into one value per field when nothing but plain loads, plain stores and small
//! copies can see it. Over the crates of the tree it still left three kinds of slot in memory that are as private
//! as those, and this pass makes each one a slot promotion takes ([`prepare`], which runs right before it):
//!
//! - **Carried addresses** (`carried.rs`). A slot whose address is a block parameter that an edge of its own loop
//!   passes back: the iterator an inlined `all`, `any` or `position` steps. The parameter becomes a `stack_addr`.
//! - **Fills** (`fill.rs`). A slot a `memset` of a few constant bytes zeroes: the call becomes stores, cut where the
//!   slot's fields are.
//! - **Overhangs** (`overhang.rs`). A three-byte slot read by a four-byte load: the slot grows to the load's end.
//!
//! What then still stays in memory, because its address goes to a call or it is indexed by a variable, keeps every
//! store it had, read or not. [`sweep`] runs after the mid-end and the late load elimination, and removes the
//! stores no instruction can read (`dead.rs`).
//!
//! `places.rs` says which values are slot addresses, for all four.

mod carried;
mod dead;
mod fill;
mod overhang;
mod places;
#[cfg(test)]
mod tests;

use super::switches::{Switch, Switches};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::Function;

/// The separable parts of the pass, each on unless the unit turned it off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Parts {
    /// A block parameter that holds one slot address on every way to it becomes a `stack_addr`.
    pub(super) carried: bool,
    /// A small `memset` over a slot becomes stores.
    pub(super) fills: bool,
    /// A slot grows to the end of an access that starts inside it.
    pub(super) overhangs: bool,
}

impl Parts {
    /// Every part on: what a unit that names no switch gets.
    #[cfg(test)]
    pub(super) const ALL: Self = Self { carried: true, fills: true, overhangs: true };

    /// The parts a unit's switches leave on.
    pub(super) const fn of(switches: Switches) -> Self {
        Self {
            carried: switches.on(Switch::SroaCarried),
            fills: switches.on(Switch::SroaFills),
            overhangs: switches.on(Switch::SroaOverhangs),
        }
    }
}

/// What [`prepare`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Prepared {
    /// Block parameters that carried a slot address and are now a `stack_addr`.
    pub(super) carried: usize,
    /// Calls of `memset` written as stores.
    pub(super) fills: usize,
    /// Slots that grew to hold an access.
    pub(super) overhangs: usize,
}

impl Prepared {
    pub(super) const fn any(&self) -> bool {
        self.carried > 0 || self.fills > 0 || self.overhangs > 0
    }
}

/// Rewrites what keeps a private slot from promotion, with the parts the unit's switches leave on.
pub(super) fn prepare(func: &mut Function, switches: Switches) -> Prepared {
    prepare_parts(func, Parts::of(switches))
}

fn prepare_parts(func: &mut Function, parts: Parts) -> Prepared {
    let mut prepared = Prepared::default();
    if func.sized_stack_slots.is_empty() {
        return prepared;
    }
    let mut places = places::places(func);
    if places.is_empty() {
        return prepared;
    }
    if parts.carried {
        prepared.carried = carried::settle(func, &mut places);
    }
    if parts.overhangs {
        prepared.overhangs = overhang::grow(func, &places);
    }
    if parts.fills {
        prepared.fills = fill::spell(func, &places);
    }
    prepared
}

/// Removes the stores to frame slots that no instruction can read. Returns how many went.
pub(super) fn sweep(func: &mut Function, cfg: &ControlFlowGraph, domtree: &DominatorTree) -> usize {
    let places = places::places(func);
    dead::sweep(func, cfg, domtree, &places)
}

/// Whether [`sweep`] could find anything: the function has a slot.
pub(super) fn holds_a_slot(func: &Function) -> bool {
    !func.sized_stack_slots.is_empty()
}
