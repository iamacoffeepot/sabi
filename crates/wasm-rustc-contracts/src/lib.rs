//! Contracts v1: the artifact kinds that pass between programs, as Rust types with the exact bytes that
//! `contracts/README.md` states. That page is the contract; this crate is its reference implementation.
//!
//! The crate is `no_std` with `alloc` and depends only on `wasm-rustc-digest`, so a `wasm32-wasip1` program and the native
//! harness use the same code.
//!
//! ```
//! use wasm_rustc_contracts::{Blob, Kind, SourceTree, frame, reference, unframe};
//!
//! let file = frame(&Blob(b"#![no_std]".to_vec())).unwrap();
//! let mut tree = SourceTree::default();
//! tree.files.insert("src/lib.rs".into(), reference::<Blob>(&file));
//!
//! let framed = frame(&tree).unwrap();
//! assert_eq!(&framed[..8], &SourceTree::TAG.bytes());
//! assert_eq!(unframe::<SourceTree>(&framed).unwrap(), tree);
//! ```

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod artifact;
mod kinds;
mod plain;
mod reference;

pub use artifact::{Kind, KindRow, citations, frame, kind_name, kinds, reference, tag_of, unframe};
pub use kinds::analyse::{
    AnalyseInput, AnalyseOutcome, AnalyseResult, LinkDirectives, LinkerLint, NamedNativeLibrary, OutputFile,
};
pub use kinds::emit::{EmitOutcome, EmitResult, Refusal};
pub use kinds::leaf::{Blob, CheckedBodies, CrateMetadata, Module, Object};
pub use kinds::library::{Library, LibraryCode, LibrarySet};
pub use kinds::link::{
    LinkInput, LinkLibraries, LinkLibrary, LinkOutcome, LinkOutput, LinkResult, NativeLibrary, Unlinkable,
};
pub use kinds::options::{EnvironmentVariable, LintFlag, LintLevel, Options, UnstableFeatures};
pub use kinds::source::{Diagnostics, SourceTree};
pub use kinds::task::{
    Bodies, BodiesTask, CheckBodiesTask, CheckGroupTask, CompareCheckedTask, ComparedChecked, CrateSize, ItemName,
    LowerUnitTask, LoweredUnits, OptimiseGroupTask, Units,
};
pub use kinds::tokens::{MACRO_FRAME_MARKER, MacroStep, TokensReply, TokensRequest, macro_frame};
pub use kinds::unit::{
    DataContents, DataObject, DataRelocation, DebugUnit, Function, FunctionEncoding, Linkage, SourceLocation, Symbol,
    SymbolKind, UnitIr, WasmImport,
};
pub use plain::{DecodeError, Plain, Reader, from_plain, to_plain};
pub use reference::{ErasedRef, Ref, TAG_BYTES, Tag};
pub use wasm_rustc_digest::Digest;

#[cfg(test)]
mod tests;
