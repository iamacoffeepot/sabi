//! The emit program: one `UnitIr` artifact in, one `EmitResult` out, which names a relocatable WASM object or says
//! why the unit has none.
//!
//! It knows nothing about rustc. A unit is a symbol table, Cranelift IR function bodies and data objects; the object
//! is in the format of the tool conventions' `Linking.md`, which a WASM linker reads. Cranelift's mid-end and the
//! lowering to WASM come from the pinned `clif-to-wasm` crate; this crate reads the artifact and replays it into
//! that crate's `cranelift_module::Module`.

pub mod alloc;
pub mod guard;
pub mod object;
pub mod plain;
pub mod result;
pub mod unit_ir;

pub use object::{EmitError, emit_object, emit_object_with_fallbacks};

use result::EmitResult;
use sabi_digest::Digest;

/// The Cranelift version this program is built with. A unit written by any other version is refused, because the
/// text form of the IR is only promised to read back under the version that wrote it.
pub const CRANELIFT_VERSION: &str = cranelift_codegen::VERSION;

/// What a run leaves: the root result, and the artifacts it refers to.
pub struct Output {
    /// The framed bytes of the `EmitResult` artifact.
    pub result: Vec<u8>,
    /// The artifacts the result refers to: the object when the unit was emitted, nothing when it was refused.
    pub staged: Vec<Staged>,
    /// Each time a function was compiled without optional passes (`guard.rs`), in the unit's order: notes for
    /// the build, which are no part of the result.
    pub fallbacks: Vec<guard::FunctionFallback>,
}

/// One artifact to stage beside the result.
pub struct Staged {
    /// The artifact's digest as 64 hexadecimal digits, which is its file name under `/out/staged`.
    pub name: String,
    /// The artifact's framed bytes.
    pub framed: Vec<u8>,
}

/// Turns the framed bytes of a `UnitIr` artifact into an `EmitResult` and the object it names.
///
/// A unit that cannot be emitted is a result, `Refused`, and not an error: it is a property of the unit. The only
/// error is input that is not a `UnitIr` at all, which is a defect of whatever produced it.
pub fn run(input: &[u8]) -> Result<Output, unit_ir::DecodeError> {
    let unit = unit_ir::decode(input)?;

    let mut fallbacks = Vec::new();
    let object = match emit_object_with_fallbacks(&unit, &mut fallbacks) {
        Ok(object) => object,
        Err(refusals) => {
            let result = result::encode(&EmitResult::Refused { refusals });
            return Ok(Output { result, staged: Vec::new(), fallbacks });
        }
    };

    let mut framed = Vec::with_capacity(unit_ir::OBJECT_TAG.len() + object.len());
    framed.extend_from_slice(&unit_ir::OBJECT_TAG);
    framed.extend_from_slice(&object);
    let digest = Digest::of(&framed);
    let name = String::from_utf8(digest.hex().to_vec()).expect("hexadecimal digits are ASCII");

    let result = result::encode(&EmitResult::Emitted { object: *digest.bytes() });
    Ok(Output { result, staged: vec![Staged { name, framed }], fallbacks })
}
