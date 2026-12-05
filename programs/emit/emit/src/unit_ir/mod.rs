//! The `UnitIr` artifact kind, `wasm_rustc.unit_ir.v1`, as `contracts/README.md` lays it out: one codegen unit stopped at
//! Cranelift IR.
//!
//! The types mirror the page field for field. `decode` and `encode` are written from the page alone, so this crate
//! and team harness's `rp-contracts` are two readings of one contract.

mod decode;
mod encode;

pub use decode::{DecodeError, decode};
pub use encode::encode;

/// The eight bytes that begin an `wasm_rustc.unit_ir.v1` artifact: FNV-1a of the kind name, little-endian.
pub const UNIT_IR_TAG: [u8; 8] = 0x254e_9291_8b58_1062_u64.to_le_bytes();

/// The eight bytes that begin an `wasm_rustc.object.v1` artifact.
pub const OBJECT_TAG: [u8; 8] = 0x37a2_6a9c_b958_d7e9_u64.to_le_bytes();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitIr {
    /// The codegen unit's name.
    pub name: String,
    /// The target triple the IR was lowered for.
    pub target: String,
    /// The Cranelift version that wrote the function bodies.
    pub cranelift_version: String,
    /// Cranelift shared settings by name, in ascending key order.
    pub flags: Vec<(String, String)>,
    /// The symbol table: a symbol's index here is its id everywhere else in the unit.
    pub symbols: Vec<Symbol>,
    pub functions: Vec<Function>,
    pub data: Vec<DataObject>,
    pub source_files: Vec<String>,
    pub source_locations: Vec<SourceLocation>,
    /// What a debug-information unit needs beyond locations. `None` means the crate was compiled without debug
    /// information; it is fixed when the unit is decoded.
    pub debug: Option<DebugUnit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugUnit {
    /// As rustc writes `DW_AT_producer`.
    pub producer: String,
    /// The compilation directory: a `SourceTree` path or a remapped one, never a host path.
    pub directory: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    /// The linker-level symbol name.
    pub name: String,
    pub linkage: Linkage,
    pub kind: SymbolKind,
}

/// As `cranelift_module::Linkage`, with the page's selectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Linkage {
    Import = 0,
    Local = 1,
    Preemptible = 2,
    Hidden = 3,
    Export = 4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymbolKind {
    /// The signature is Cranelift's text form, such as `(i32, i64) -> i32 system_v`.
    ///
    /// `import` says where an imported function comes from. `None` means the item names no module: the function
    /// is imported from `env` under its symbol name, or the symbol is not an import at all. It is fixed when the
    /// unit is decoded, and a decoder refuses `Some` on a symbol that is not `Import`.
    Function { signature: String, import: Option<WasmImport> },
    Data { thread_local: bool },
}

/// Where an imported function comes from, as `#[link(wasm_import_module = "...")]` and `#[link_name = "..."]` say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmImport {
    pub module: String,
    pub field: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    /// Index into `symbols`.
    pub symbol: u32,
    /// Index into `source_locations` of the function's definition. `None` means the producer did not know it; it
    /// is fixed when the unit is decoded.
    pub location: Option<u32>,
    pub encoding: FunctionEncoding,
    /// The function in the encoding named.
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionEncoding {
    /// UTF-8, as `cranelift_codegen::write_function` prints it.
    ClifText = 0,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataObject {
    /// Index into `symbols`.
    pub symbol: u32,
    pub writable: bool,
    pub align_bytes: u64,
    /// A custom section name, when the item asks for one.
    pub section: Option<String>,
    /// Kept even when nothing refers to it.
    pub used: bool,
    pub contents: DataContents,
    /// Sorted ascending by `offset_bytes`.
    pub relocations: Vec<DataRelocation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataContents {
    Zeros { size_bytes: u64 },
    Bytes { bytes: Vec<u8> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataRelocation {
    pub offset_bytes: u32,
    /// Index into `symbols`: a function or a data object.
    pub symbol: u32,
    pub addend: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceLocation {
    /// Index into `source_files`.
    pub file: u32,
    /// From 1.
    pub line: u32,
    /// From 1, in UTF-8 bytes.
    pub column: u32,
}
