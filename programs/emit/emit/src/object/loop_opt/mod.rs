//! Loop passes on optimised Cranelift IR, run after the last of the steps that read a loop tested at its head.
//!
//! - [`rotate`] turns a loop tested at its head into a test before the loop and a loop tested at its foot, so
//!   that the body's first block is the header and what stands at its top runs on every entry.
//! - [`carried`] takes loads out of loops: a load of bytes the loop leaves alone becomes one load before the
//!   loop, and a load of bytes each turn stores becomes a value the loop carries from turn to turn.
//!
//! Each is a step of `pipeline.rs` behind its own switch, and runs through the guard. `switches.rs` says which
//! parts a unit gets unless it names them, with what each was measured to do to the tree's program.
//!
//! A third pass was measured and not written: a second copy of a counted loop without its index tests, entered
//! when the loop's bound is within the length. The tree's units hold 1,751 unsigned tests in loops with a cold
//! side, 413 of them against a value the loop does not compute. With every one of those 413 taken out, which no
//! sound pass could do, the tree's program spent 0.087% less fuel: less than the copies and their tests before
//! the loops would cost.

pub(super) mod carried;
pub(super) mod rotate;

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "unit tests")]
mod tests;
