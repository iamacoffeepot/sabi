//! The `EmitResult` artifact kind, `wasm_rustc.emit.result.v1`, as `contracts/README.md` lays it out: emit's root result,
//! which is an object or the reasons there is none.

use crate::plain::{PlainError, Reader, Writer};
use crate::unit_ir::OBJECT_TAG;

/// The eight bytes that begin an `wasm_rustc.emit.result.v1` artifact: FNV-1a of the kind name, little-endian.
pub const EMIT_RESULT_TAG: [u8; 8] = 0x11b8_ece8_5101_3148_u64.to_le_bytes();

/// The size of an artifact's digest.
pub const DIGEST_BYTES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmitResult {
    /// At least one refusal, in symbol-table order.
    Refused { refusals: Vec<Refusal> },
    /// The digest of the `Object` artifact the unit became.
    Emitted { object: [u8; DIGEST_BYTES] },
}

/// Why a unit, or one function or data object of it, cannot be emitted. It is a property of the unit: the same unit
/// is refused every time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Index into the unit's symbols of the function or data object refused. `None` means the unit as a whole is
    /// refused; it is fixed when the refusal is made.
    pub symbol: Option<u32>,
    /// Index into the unit's source locations of the refused instruction. `None` means emit does not know the
    /// instruction; it is fixed when the refusal is made.
    pub location: Option<u32>,
    /// For people: one line, no host paths.
    pub message: String,
}

/// Encodes an `EmitResult` as framed bytes: the kind tag, then the plain payload.
pub fn encode(result: &EmitResult) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.raw(&EMIT_RESULT_TAG);
    match result {
        EmitResult::Refused { refusals } => {
            writer.u32(0);
            writer.count(refusals.len());
            for refusal in refusals {
                optional_index(&mut writer, refusal.symbol);
                optional_index(&mut writer, refusal.location);
                writer.string(&refusal.message);
            }
        }
        EmitResult::Emitted { object } => {
            writer.u32(1);
            writer.raw(&OBJECT_TAG);
            writer.raw(object);
        }
    }
    writer.finish()
}

fn optional_index(writer: &mut Writer, index: Option<u32>) {
    match index {
        Some(index) => {
            writer.bool(true);
            writer.u32(index);
        }
        None => writer.bool(false),
    }
}

/// Why framed bytes are not an `EmitResult` artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultError {
    /// The first eight bytes are not the `wasm_rustc.emit.result.v1` tag.
    WrongKind,
    /// The reference in `Emitted` does not carry the `wasm_rustc.object.v1` tag.
    WrongReference,
    /// `Refused` with no refusals, which the contract does not allow.
    NoRefusals,
    Plain(PlainError),
}

impl std::fmt::Display for ResultError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResultError::WrongKind => write!(out, "the bytes do not begin with the wasm_rustc.emit.result.v1 tag"),
            ResultError::WrongReference => write!(out, "the result refers to something that is not an wasm_rustc.object.v1"),
            ResultError::NoRefusals => write!(out, "the result is `Refused` with no refusals"),
            ResultError::Plain(error) => write!(out, "wasm_rustc.emit.result.v1 payload: {error}"),
        }
    }
}

impl std::error::Error for ResultError {}

impl From<PlainError> for ResultError {
    fn from(error: PlainError) -> Self {
        ResultError::Plain(error)
    }
}

/// Decodes the framed bytes of an `EmitResult` artifact. The emit program only writes this kind; the decoder is for
/// the checks, which read what the program wrote.
pub fn decode(framed: &[u8]) -> Result<EmitResult, ResultError> {
    let payload = framed.strip_prefix(&EMIT_RESULT_TAG).ok_or(ResultError::WrongKind)?;
    let mut reader = Reader::new(payload);

    let result = match reader.u32("outcome")? {
        0 => {
            let refusals = reader.sequence("refusals", |reader| {
                let symbol = if reader.option("refusal symbol")? { Some(reader.u32("refusal symbol")?) } else { None };
                let location = if reader.option("refusal location")? { Some(reader.u32("refusal location")?) } else { None };
                let message = reader.string("refusal message")?.to_owned();
                Ok(Refusal { symbol, location, message })
            })?;
            if refusals.is_empty() {
                return Err(ResultError::NoRefusals);
            }
            EmitResult::Refused { refusals }
        }
        1 => {
            let mut tag = [0; 8];
            for byte in &mut tag {
                *byte = reader.u8("object reference tag")?;
            }
            if tag != OBJECT_TAG {
                return Err(ResultError::WrongReference);
            }
            let mut object = [0; DIGEST_BYTES];
            for byte in &mut object {
                *byte = reader.u8("object reference digest")?;
            }
            EmitResult::Emitted { object }
        }
        selector => return Err(PlainError::BadSelector { field: "outcome", selector }.into()),
    };
    reader.finish()?;
    Ok(result)
}
