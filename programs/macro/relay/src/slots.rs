//! The table of clients, and which macro each one stands for.
//!
//! A `Client` is one function pointer with no room for data, so a client cannot carry "program P, macro 3". The
//! relay therefore owns a fixed table of [`SLOT_COUNT`] functions that differ only in a number, and a registry from
//! that number to the program and macro index. A compilation that loads more macros than the table has slots is
//! refused with [`SlotsFull`]; the limit is recorded in `EXCLUSIONS.md`.

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use wasm_rustc_macro_abi::mirror::{BridgeConfig, Buffer, RunClient};

use crate::conversation;
use crate::host::MacroProgram;

pub const SLOT_COUNT: usize = 4096;

/// What one slot stands for.
#[derive(Clone)]
pub(crate) struct Registered {
    pub program: Arc<dyn MacroProgram>,
    pub macro_index: u32,
}

/// Slot `n` of the table stands for entry `n` here. Entries are only ever added.
static REGISTERED: RwLock<Vec<Registered>> = RwLock::new(Vec::new());

#[derive(Debug, PartialEq, Eq)]
pub struct SlotsFull {
    pub asked: u32,
    pub free: usize,
}

impl fmt::Display for SlotsFull {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "a proc macro crate declares {} macros and {} of the {SLOT_COUNT} proc macro slots are free",
            self.asked, self.free
        )
    }
}

impl std::error::Error for SlotsFull {}

/// The client functions for one loaded macro crate, in the order of its declaration table. Seen as `Client`s
/// (`wasm_rustc_macro_abi::mirror::clients_as`), this is what the loader's `dlsym_proc_macros` returns in place of the
/// table it would read from a dynamic library.
pub fn clients_for(program: Arc<dyn MacroProgram>, macro_count: u32) -> Result<&'static [RunClient], SlotsFull> {
    let mut registered = REGISTERED.write().unwrap_or_else(PoisonError::into_inner);

    let first = registered.len();
    let free = SLOT_COUNT - first;
    let end = first + macro_count as usize;
    if end > SLOT_COUNT {
        return Err(SlotsFull { asked: macro_count, free });
    }

    registered.extend((0..macro_count).map(|macro_index| Registered { program: Arc::clone(&program), macro_index }));
    Ok(&table()[first..end])
}

/// A copy of the slot's entry, so that no lock is held while the expansion runs: expansions nest.
pub(crate) fn registered(slot: usize) -> Option<Registered> {
    REGISTERED.read().unwrap_or_else(PoisonError::into_inner).get(slot).cloned()
}

extern "C" fn run_slot<const SLOT: usize>(config: BridgeConfig<'_>) -> Buffer {
    conversation::run(SLOT, config)
}

macro_rules! sixteen {
    ($entry:ident, $base:expr) => {
        [
            $entry!($base),
            $entry!($base + 1),
            $entry!($base + 2),
            $entry!($base + 3),
            $entry!($base + 4),
            $entry!($base + 5),
            $entry!($base + 6),
            $entry!($base + 7),
            $entry!($base + 8),
            $entry!($base + 9),
            $entry!($base + 10),
            $entry!($base + 11),
            $entry!($base + 12),
            $entry!($base + 13),
            $entry!($base + 14),
            $entry!($base + 15),
        ]
    };
}

macro_rules! slot {
    ($index:expr) => {
        run_slot::<{ $index }> as RunClient
    };
}

macro_rules! row {
    ($base:expr) => {
        sixteen!(slot, $base * 16)
    };
}

macro_rules! plane {
    ($base:expr) => {
        sixteen!(row, $base * 16)
    };
}

/// 16 x 16 x 16 client functions; entry `[a][b][c]` runs slot `(a * 16 + b) * 16 + c`, which is its position when flattened.
static TABLE: [[[RunClient; 16]; 16]; 16] = sixteen!(plane, 0);

fn table() -> &'static [RunClient] {
    TABLE.as_flattened().as_flattened()
}

const _: () = assert!(size_of::<[[[RunClient; 16]; 16]; 16]>() == SLOT_COUNT * size_of::<RunClient>());
