//! One codegen unit, stopped at Cranelift IR (draft).

use super::{ascends, require};
use crate::artifact::plain_kind;
use crate::plain::{DecodeError, plain_choice, plain_enum, plain_struct};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

plain_choice! {
    /// How a symbol links, as `cranelift_module::Linkage`.
    pub enum Linkage {
        /// Defined elsewhere.
        Import = 0,
        /// Defined here, seen only in this unit.
        Local = 1,
        /// Defined here, and another definition may take its place.
        Preemptible = 2,
        /// Defined here, seen within the linked module only.
        Hidden = 3,
        /// Defined here, seen by all.
        Export = 4,
    }
}

plain_struct! {
    /// Where an imported function comes from, when not from module `env` under its symbol name.
    pub struct WasmImport {
        /// The module, as `#[link(wasm_import_module = "...")]` names it.
        pub module: String,
        /// The field in that module, as `#[link_name = "..."]` names it or else the item's name.
        pub field: String,
    }
}

plain_enum! {
    /// What a symbol names.
    pub enum SymbolKind {
        /// A function.
        Function = 0 {
            /// Its signature in Cranelift's text form.
            signature: String,
            /// Its import module and field: only on an `Import` symbol, and none means `env` and the symbol name.
            import: Option<WasmImport>,
        },
        /// A data object.
        Data = 1 {
            /// Whether each thread has its own.
            thread_local: bool,
        },
    }
}

plain_struct! {
    /// One entry of a unit's symbol table.
    pub struct Symbol {
        /// The linker-level name.
        pub name: String,
        /// How it links.
        pub linkage: Linkage,
        /// What it names.
        pub kind: SymbolKind,
    }
}

plain_choice! {
    /// How a function body is written.
    pub enum FunctionEncoding {
        /// Cranelift's text form, as `write_function` prints and `cranelift-reader` parses.
        ClifText = 0,
    }
}

plain_struct! {
    /// A function the unit defines.
    pub struct Function {
        /// Index into the unit's symbols.
        pub symbol: u32,
        /// Index into the unit's source locations of the function's definition, when known.
        pub location: Option<u32>,
        /// How `body` is written.
        pub encoding: FunctionEncoding,
        /// The function.
        pub body: Vec<u8>,
    }
}

plain_enum! {
    /// A data object's initial contents.
    pub enum DataContents {
        /// All zero.
        Zeros = 0 {
            /// How many bytes.
            size_bytes: u64,
        },
        /// These bytes.
        Bytes = 1 {
            /// The bytes.
            bytes: Vec<u8>,
        },
    }
}

plain_struct! {
    /// A symbol's address to write into a data object.
    pub struct DataRelocation {
        /// Where in the object.
        pub offset_bytes: u32,
        /// Index into the unit's symbols.
        pub symbol: u32,
        /// Added to the address.
        pub addend: i64,
    }
}

plain_struct! {
    /// A data object the unit defines.
    pub struct DataObject {
        /// Index into the unit's symbols.
        pub symbol: u32,
        /// Whether it may be written at run time.
        pub writable: bool,
        /// Its alignment, a power of two.
        pub align_bytes: u64,
        /// A section name, when the item asks for one (`#[link_section]`). In the object the data stays ordinary
        /// data and its contents are also in a WASM custom section of this name; `.init_array` is a list of
        /// functions to run at start, which emit refuses for now.
        pub section: Option<String>,
        /// Kept even when nothing refers to it.
        pub used: bool,
        /// Its initial contents.
        pub contents: DataContents,
        /// Addresses to write into it, ascending by offset.
        pub relocations: Vec<DataRelocation>,
    }
}

plain_struct! {
    /// A position in a source file.
    pub struct SourceLocation {
        /// Index into the unit's source files.
        pub file: u32,
        /// The line, from 1.
        pub line: u32,
        /// The column, from 1, in UTF-8 bytes.
        pub column: u32,
    }
}

plain_struct! {
    /// What a unit's debug information needs beyond locations.
    pub struct DebugUnit {
        /// As rustc writes `DW_AT_producer`.
        pub producer: String,
        /// The compilation directory: a `SourceTree` path or a remapped one, never a host path.
        pub directory: String,
    }
}

plain_struct! {
    /// One codegen unit: everything the emit program needs, and nothing of rustc.
    pub struct UnitIr {
        /// The codegen unit's name.
        pub name: String,
        /// The target triple the IR was lowered for.
        pub target: String,
        /// The Cranelift version that wrote the function bodies.
        pub cranelift_version: String,
        /// Cranelift shared settings by name.
        pub flags: BTreeMap<String, String>,
        /// The symbol table. A symbol's index is its id everywhere else in the unit.
        pub symbols: Vec<Symbol>,
        /// Functions the unit defines.
        pub functions: Vec<Function>,
        /// Data objects the unit defines.
        pub data: Vec<DataObject>,
        /// Paths that locations point into.
        pub source_files: Vec<String>,
        /// The location table that instructions index.
        pub source_locations: Vec<SourceLocation>,
        /// Present when the crate was compiled with debug information.
        pub debug: Option<DebugUnit>,
    }
}

impl Symbol {
    /// Whether the symbol names an import module only if it is an import.
    fn imports_only_when_imported(&self) -> bool {
        let names_module = matches!(self.kind, SymbolKind::Function { import: Some(_), .. });
        !names_module || self.linkage == Linkage::Import
    }
}

impl UnitIr {
    /// The symbol at `index` when it is defined in this unit.
    fn defined(&self, index: u32) -> Option<&Symbol> {
        let symbol = self.symbols.get(usize::try_from(index).ok()?)?;
        (symbol.linkage != Linkage::Import).then_some(symbol)
    }

    /// Whether `index` names a function this unit defines.
    fn defines_function(&self, index: u32) -> bool {
        self.defined(index).is_some_and(|symbol| matches!(symbol.kind, SymbolKind::Function { .. }))
    }

    /// Whether `index` names a data object this unit defines.
    fn defines_data(&self, index: u32) -> bool {
        self.defined(index).is_some_and(|symbol| matches!(symbol.kind, SymbolKind::Data { .. }))
    }

    /// Whether `object` keeps its own rules: a power-of-two alignment, and relocations that ascend and name symbols.
    fn fits(&self, object: &DataObject) -> bool {
        let aligned = object.align_bytes.is_power_of_two();
        let ordered = ascends(&object.relocations, |first, second| first.offset_bytes < second.offset_bytes);
        let named = object.relocations.iter().all(|relocation| (relocation.symbol as usize) < self.symbols.len());
        aligned && ordered && named
    }

    fn check(&self) -> Result<(), DecodeError> {
        let functions = self.functions.iter().all(|function| self.defines_function(function.symbol));
        require(functions, "a function's symbol is a function this unit defines")?;

        let data = self.data.iter().all(|object| self.defines_data(object.symbol));
        require(data, "a data object's symbol is data this unit defines")?;

        let objects = self.data.iter().all(|object| self.fits(object));
        require(objects, "a data object is aligned to a power of two, its relocations ascend and name symbols")?;

        let located = self.source_locations.iter().all(|location| (location.file as usize) < self.source_files.len());
        require(located, "a source location's file is in the unit's source files")?;

        let defined_at = self.functions.iter().filter_map(|function| function.location);
        let in_table = defined_at.into_iter().all(|location| (location as usize) < self.source_locations.len());
        require(in_table, "a function's location is in the unit's source locations")?;

        let named_imports = self.symbols.iter().all(Symbol::imports_only_when_imported);
        require(named_imports, "only an imported function names an import module")
    }
}

plain_kind!(UnitIr, "wasm_rustc.unit_ir.v1", UnitIr::check);
