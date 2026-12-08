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
use crate::kinds::leaf::CheckedBodies;
use crate::kinds::unit::UnitIr;
use crate::plain::{DecodeError, Reader, plain_struct};
use crate::reference::{ErasedRef, Ref};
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

plain_struct! {
    /// The units a program owes: what the analyse program leaves at `/out/units` when its compilation pauses with
    /// code generation started, the crate split into units and none lowered, and takes away again when it goes
    /// on. A runner reads it to give each unit to a `LowerUnitTask`.
    pub struct Units {
        /// The name of every unit the crate is lowered as, the allocator shim's among them, ascending by bytes,
        /// none twice: the `name` of each `UnitIr` the compilation gives.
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

plain_struct! {
    /// The units of a crate as tasks lowered them: what a runner gives, at `/in/units`, to the program whose
    /// compilation paused with code generation started, so that it lists them and lowers none.
    pub struct LoweredUnits {
        /// One for each name of the `Units` the program answered, in that order.
        pub units: Vec<Ref<UnitIr>>,
    }
}

plain_kind!(LoweredUnits, "wasm_rustc.analyse.lowered_units.v1");

plain_struct! {
    /// The task that checks some bodies of the crate (their types, their borrows, their MIR) and writes what it
    /// worked out. The answer is a `CheckedBodies`.
    pub struct CheckBodiesTask {
        /// The bodies, as a `Bodies` names them, in ascending order of crate id and then path hash, none twice.
        pub bodies: Vec<ItemName>,
    }
}

impl CheckBodiesTask {
    /// The task's own rule: the names ascend.
    fn check(&self) -> Result<(), DecodeError> {
        let before = |first: &ItemName, second: &ItemName| {
            (first.crate_id, first.path_hash) < (second.crate_id, second.path_hash)
        };
        require(ascends(&self.bodies, before), "bodies ascend by crate id and path hash, none twice")
    }
}

plain_kind!(CheckBodiesTask, "wasm_rustc.analyse.task.check_bodies.v1", CheckBodiesTask::check);

plain_struct! {
    /// How large a crate is, as far as the program compiling it has got: what the analyse program leaves at
    /// `/out/size` when its compilation pauses, and takes away again when it goes on. A runner reads it to decide
    /// how many tasks the crate is worth, without a task to tell it.
    pub struct CrateSize {
        /// How many definitions the crate has so far.
        pub definitions: u64,
    }
}

plain_kind!(CrateSize, "wasm_rustc.analyse.crate_size.v1");

plain_struct! {
    /// The task that checks one group of the crate's bodies and writes what a compilation that goes on takes from
    /// a check: the bodies' types, their borrow checks, and their MIR as far as its drops elaborated. The crate's
    /// bodies, in the order of the source, are split into `groups` groups of about equal weight, an item's bodies
    /// kept together, and the task checks group `group`, counted from zero: every task of one crate splits them
    /// alike, so nobody has to list them first. A group may hold no body. The answer is a `CheckedBodies`.
    pub struct CheckGroupTask {
        /// Which group: less than `groups`.
        pub group: u64,
        /// How many groups the crate's bodies are split into: at least one.
        pub groups: u64,
    }
}

impl CheckGroupTask {
    /// The task's own rule: the group is one of the groups.
    fn check(&self) -> Result<(), DecodeError> {
        require(self.group < self.groups, "the group is one of the groups")
    }
}

plain_kind!(CheckGroupTask, "wasm_rustc.analyse.task.check_group.v1", CheckGroupTask::check);

plain_struct! {
    /// The task that builds the optimised MIR of one group of a crate's bodies, for the compilation that goes on.
    /// It is for a compilation paused after its analysis, where every body is checked and none is optimised. The
    /// bodies are split as a `CheckGroupTask` splits them, and the task optimises group `group`, counted from
    /// zero. The answer is a `CheckedBodies`.
    pub struct OptimiseGroupTask {
        /// Which group: less than `groups`.
        pub group: u64,
        /// How many groups the crate's bodies are split into: at least one.
        pub groups: u64,
    }
}

impl OptimiseGroupTask {
    /// The task's own rule: the group is one of the groups.
    fn check(&self) -> Result<(), DecodeError> {
        require(self.group < self.groups, "the group is one of the groups")
    }
}

plain_kind!(OptimiseGroupTask, "wasm_rustc.analyse.task.optimise_group.v1", OptimiseGroupTask::check);

plain_struct! {
    /// The task that reads a `CheckedBodies` another instance wrote, checks the same bodies itself, and compares
    /// the two. The runner gives the `CheckedBodies` at `/in/checked`. The answer is a `ComparedChecked`; a
    /// difference has no answer.
    pub struct CompareCheckedTask {
        /// What to read and compare.
        pub checked: Ref<CheckedBodies>,
    }
}

plain_kind!(CompareCheckedTask, "wasm_rustc.analyse.task.compare_checked.v1");

plain_struct! {
    /// The answer to a `CompareCheckedTask`: every body read was the body this instance worked out.
    pub struct ComparedChecked {
        /// How many bodies were compared.
        pub bodies: u64,
    }
}

plain_kind!(ComparedChecked, "wasm_rustc.analyse.compared_checked.v1");
