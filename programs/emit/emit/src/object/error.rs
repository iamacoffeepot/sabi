//! Why a unit could not be turned into an object.

use std::fmt;

#[derive(Debug)]
pub enum EmitError {
    /// The unit was written by a Cranelift version other than the one this program is built with.
    CraneliftVersion { unit: String },
    /// The unit was lowered for a target this program does not emit for.
    Target { target: String },
    /// A Cranelift shared setting the unit names does not exist or does not take the value given.
    Setting { name: String, value: String, reason: String },
    /// The settings cannot make a frontend ISA.
    Isa(String),
    /// A function symbol's signature is not Cranelift's text form.
    Signature { symbol: String, reason: String },
    /// A symbol could not be declared.
    Declare { symbol: String, reason: String },
    /// An index does not name a symbol of the unit.
    NoSuchSymbol { index: u32, wanted_by: String },
    /// A symbol is used as the wrong kind: a function defined as data, or the reverse.
    WrongKind { symbol: String, wanted: &'static str },
    /// A definition names an imported symbol.
    DefinesImport { symbol: String },
    /// A data object could not be defined.
    Data { symbol: String, reason: String },
    /// A function body is not one function in the encoding named.
    Body { symbol: String, reason: String },
    /// A function body's signature differs from its symbol's.
    SignatureMismatch { symbol: String, declared: String, body: String },
    /// A function body names something outside namespace 0, the only one the contract uses.
    Namespace { symbol: String, namespace: u32 },
    /// A function could not be compiled.
    Function { symbol: String, reason: String },
    /// A function calls one of Cranelift's library functions with value types other than those of the unit's
    /// symbol of that name, which the call is bound to.
    LibraryCall { symbol: String, callee: String, called_as: String, declared: String },
    /// The unit asks for debug information that cannot be written for the object.
    DebugInformation { reason: String },
    /// The unit lists functions to call at start that cannot be written into the object.
    Initialisers { reason: String },
}

impl fmt::Display for EmitError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EmitError::CraneliftVersion { unit } => {
                write!(out, "the unit was written by Cranelift {unit}; this program is built with {}", crate::CRANELIFT_VERSION)
            }
            EmitError::Target { target } => write!(out, "no emission for target `{target}`"),
            EmitError::Setting { name, value, reason } => write!(out, "setting `{name}={value}`: {reason}"),
            EmitError::Isa(reason) => write!(out, "frontend ISA: {reason}"),
            EmitError::Signature { symbol, reason } => write!(out, "signature of `{symbol}`: {reason}"),
            EmitError::Declare { symbol, reason } => write!(out, "declaring `{symbol}`: {reason}"),
            EmitError::NoSuchSymbol { index, wanted_by } => write!(out, "{wanted_by} names symbol {index}, which the unit does not have"),
            EmitError::WrongKind { symbol, wanted } => write!(out, "`{symbol}` is not {wanted}"),
            EmitError::DefinesImport { symbol } => write!(out, "`{symbol}` is imported and also defined"),
            EmitError::Data { symbol, reason } => write!(out, "data `{symbol}`: {reason}"),
            EmitError::Body { symbol, reason } => write!(out, "body of `{symbol}`: {reason}"),
            EmitError::SignatureMismatch { symbol, declared, body } => {
                write!(out, "`{symbol}` is declared `{declared}` but its body is `{body}`")
            }
            EmitError::Namespace { symbol, namespace } => {
                write!(out, "body of `{symbol}` names namespace {namespace}; only namespace 0 is used")
            }
            EmitError::Function { symbol, reason } => write!(out, "function `{symbol}`: {reason}"),
            EmitError::LibraryCall { symbol, callee, called_as, declared } => write!(
                out,
                "function `{symbol}` calls the library function `{callee}` as `{called_as}`, and the unit declares `{callee}` as `{declared}`"
            ),
            EmitError::DebugInformation { reason } => write!(out, "debug information: {reason}"),
            EmitError::Initialisers { reason } => write!(out, "functions to call at start: {reason}"),
        }
    }
}

impl std::error::Error for EmitError {}
