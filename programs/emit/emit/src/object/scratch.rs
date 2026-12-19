//! The tables one function's compilation works in, kept for the next function of the unit.
//!
//! A function used to get its tables new: a compilation context with its control-flow graph, dominator tree and
//! loop nest, and the tables of the passes, each grown from nothing to the function's size and freed after it. A
//! unit has thousands of functions, so that growing was a good part of the allocator's work and of what this
//! program copies. A unit now has one [`Scratch`]. The inliner cleans every callee in it, and each body takes it
//! for its steps and gives it back (`pipeline.rs`, [`Body::with_scratch`](super::pipeline::Body::with_scratch)),
//! so a table is as large as the largest function so far needed it and is cleared, not freed, between two.
//!
//! Nothing a table held for one function is read for the next: a scratch at rest holds a context that is cleared,
//! which Cranelift's analyses take as one never computed, and every pass table is cleared by the pass before it
//! reads it. So a function is compiled to the same bytes whatever was compiled before it, and whether it was given
//! the unit's scratch or one of its own, which is what a body outside a unit's run has.
//!
//! The shape follows the per-worker tables of Rattle's optimizer (Apache-2.0, `worker/src/zeroed.rt`), which makes
//! every large table once for a worker and hands the same ones to each function it compiles. No code or constant
//! is taken from it.

use super::promote;
use cranelift_codegen::Context;
use cranelift_codegen::ir;

/// One set of tables, for one function at a time.
pub(super) struct Scratch {
    /// The context whose analyses the steps, the mid-end and the inliner's cleaning compute in. At rest its
    /// function is an empty one.
    pub(super) context: Context,
    /// What slot promotion works in.
    pub(super) promote: promote::Scratch,
}

impl Default for Scratch {
    /// A scratch that holds nothing yet: making one allocates no table.
    fn default() -> Self {
        Self { context: Context::new(), promote: promote::Scratch::default() }
    }
}

impl Scratch {
    /// A scratch with nothing but `function` in it.
    pub(super) fn for_function(function: ir::Function) -> Self {
        Self { context: Context::for_function(function), promote: promote::Scratch::default() }
    }

    /// Puts the scratch at rest: the function it held is forgotten and its analyses describe none. The tables
    /// keep their room.
    pub(super) fn rest(&mut self) {
        self.context.clear();
    }

    /// Exchanges everything but the function with `other`: each keeps the function it holds and works on in
    /// the other's tables. The analyses that come with the tables describe another function, so the caller
    /// puts at rest the one it does not go on with, and takes the one it goes on with as not computed.
    pub(super) fn exchange_tables(&mut self, other: &mut Scratch) {
        std::mem::swap(&mut self.context.func, &mut other.context.func);
        std::mem::swap(self, other);
    }
}
