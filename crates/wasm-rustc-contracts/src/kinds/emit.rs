//! The emit program's root result.

use super::require;
use crate::artifact::plain_kind;
use crate::kinds::leaf::Object;
use crate::plain::{plain_enum, plain_struct};
use crate::reference::Ref;
use alloc::string::String;
use alloc::vec::Vec;

plain_struct! {
    /// One thing in a unit that emit cannot lower. It is a property of the unit, not of the attempt.
    pub struct Refusal {
        /// Index into the unit's symbols of the function or data object refused: none when the whole unit is.
        pub symbol: Option<u32>,
        /// Index into the unit's source locations of the refused instruction, when emit knows it.
        pub location: Option<u32>,
        /// For people: one line, no host paths.
        pub message: String,
    }
}

plain_enum! {
    /// How an emit ended.
    pub enum EmitOutcome {
        /// The unit holds something emit cannot lower.
        Refused = 0 {
            /// Every refusal in the unit, at least one, in symbol-table order.
            refusals: Vec<Refusal>,
        },
        /// The unit became an object.
        Emitted = 1 {
            /// The object.
            object: Ref<Object>,
        },
    }
}

plain_struct! {
    /// The result of emitting one unit. A refusal is a result too, and is remembered like any other.
    pub struct EmitResult {
        /// How it ended.
        pub outcome: EmitOutcome,
    }
}

plain_kind!(EmitResult, "wasm_rustc.emit.result.v1", |result| {
    let empty_refusal = matches!(&result.outcome, EmitOutcome::Refused { refusals } if refusals.is_empty());
    require(!empty_refusal, "a refused unit names at least one refusal")
});
