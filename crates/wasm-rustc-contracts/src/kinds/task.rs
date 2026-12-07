//! The tasks of the analyse program: pieces of work on a compilation paused part of the way through, and what each
//! answers.
//!
//! Each task is a kind of its own, and so is its answer: a new task is a new kind, and no kind changes for it. The
//! program tells one task from another by the tag its artifact begins with.
//!
//! A task names an item of the crate by [`ItemName`] and never by where the item stands in one compilation, so that
//! a task and its answer mean the same thing in another compilation of the crate, after an edit elsewhere in it.

use super::{ascends, require};
use crate::artifact::{Kind, plain_kind};
use crate::plain::{DecodeError, Reader, plain_struct};
use crate::reference::ErasedRef;
use alloc::string::String;
use alloc::vec::Vec;

plain_struct! {
    /// An item of a crate, by rustc's def path hash: the same two numbers in every compilation of the crate that
    /// has the item at that path, whatever else the crate holds.
    pub struct ItemName {
        /// The stable id of the crate the item is in.
        pub crate_id: u64,
        /// The hash of the item's path within its crate.
        pub path_hash: u64,
    }
}

/// A task that says nothing beyond its kind, since the crate is the one the program has paused: its artifact is
/// its tag alone.
macro_rules! bare_task {
    ($(#[$meta:meta])* $task:ident, $name:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct $task;

        impl Kind for $task {
            const NAME: &'static str = $name;

            fn write_payload(&self, _out: &mut Vec<u8>) {}

            fn read_payload(payload: &[u8]) -> Result<Self, DecodeError> {
                Reader::new(payload).finish()?;
                Ok(Self)
            }

            fn cite(&self, _out: &mut Vec<ErasedRef>) {}

            fn shape() -> String {
                String::from("nothing")
            }
        }
    };
}

bare_task!(
    /// The task that names every body of the crate being compiled. The answer is a `Bodies`.
    BodiesTask,
    "wasm_rustc.analyse.task.bodies.v1"
);

plain_struct! {
    /// The answer to a `BodiesTask`.
    pub struct Bodies {
        /// Every item of the crate that has a body (a function, a method, a closure, a constant, a static), in
        /// ascending order of crate id and then path hash, none twice.
        pub bodies: Vec<ItemName>,
    }
}

impl Bodies {
    /// The answer's own rule: the names ascend.
    fn check(&self) -> Result<(), DecodeError> {
        let before = |first: &ItemName, second: &ItemName| {
            (first.crate_id, first.path_hash) < (second.crate_id, second.path_hash)
        };
        require(ascends(&self.bodies, before), "bodies ascend by crate id and path hash, none twice")
    }
}

plain_kind!(Bodies, "wasm_rustc.analyse.bodies.v1", Bodies::check);

bare_task!(
    /// The task that splits the crate into the units it is lowered as, and names them. The answer is a `Units`.
    ///
    /// The program that has answered it holds the split, so a runner keeps that program and gives it, and not
    /// the one it began from, to the tasks that lower the units.
    UnitsTask,
    "wasm_rustc.analyse.task.units.v1"
);

plain_struct! {
    /// The answer to a `UnitsTask`.
    pub struct Units {
        /// The name of every unit the crate is lowered as, the allocator shim's among them, ascending by bytes,
        /// none twice: the `name` of each `UnitIr` the compilation gives. Empty for a crate that is not lowered:
        /// one with errors, or one nobody asked code of.
        pub names: Vec<String>,
    }
}

impl Units {
    /// The answer's own rule: the names ascend.
    fn check(&self) -> Result<(), DecodeError> {
        let sorted = ascends(&self.names, |first, second| first.as_bytes() < second.as_bytes());
        require(sorted, "unit names ascend by bytes, none twice")
    }
}

plain_kind!(Units, "wasm_rustc.analyse.units.v1", Units::check);

plain_struct! {
    /// The task that lowers one unit of the crate. The answer is the `UnitIr` the compilation gives for the unit.
    pub struct LowerUnitTask {
        /// The unit's name, as a `Units` lists it.
        pub name: String,
    }
}

plain_kind!(LowerUnitTask, "wasm_rustc.analyse.task.lower_unit.v1");
