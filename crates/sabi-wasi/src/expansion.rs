//! How far one expansion of a macro program may run, and how its end is told when it ends badly.
//!
//! Two hosts run macro programs: the interpreter inside `analyse.wasm`, and the runner's Wasmtime behind
//! `/macro-host`. What either says goes into the compiler's diagnostics, so both take the limit and the words from
//! here: the same input must give the same result whichever of them ran the macro.

/// The most fuel one expansion may spend, about one unit an instruction of the macro program. A macro that never
/// ends is stopped here and reported on its invocation. Native rustc has no such limit and waits for ever, so this is
/// a difference (`EXCLUSIONS.md`): an expansion that would end after more than this is refused too. The largest
/// expansion measured, one of `serde_derive`'s, spends 38 million units in the interpreter, a 260th of it.
///
/// The two hosts count a few instructions differently, so an expansion that spends almost exactly this much may end
/// under one and be stopped under the other.
pub const EXPANSION_FUEL: u64 = 10_000_000_000;

/// How an expansion stopped after `fuel` units is told.
#[must_use]
pub fn out_of_fuel(fuel: u64) -> String {
    format!(
        "the macro did not end within {fuel} units of the interpreter's fuel and was stopped (native rustc sets no \
         limit)"
    )
}

/// How a macro program that left with a `status` other than 0 is told.
#[must_use]
pub fn exited(status: u32) -> String {
    format!("it exited with status {status}")
}
