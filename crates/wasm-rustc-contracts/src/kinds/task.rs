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

/// The task that names every body of the crate being compiled. It says nothing more, since the crate is the one
/// the program has paused: its artifact is its tag alone. The answer is a `Bodies`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodiesTask;

impl Kind for BodiesTask {
    const NAME: &'static str = "wasm_rustc.analyse.task.bodies.v1";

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
