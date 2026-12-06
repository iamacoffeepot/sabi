//! A unit's source locations: the table that the `@XXXX` marks in its function text index.
//!
//! Upstream's backend gives an instruction a source location only while it builds debug information, and the
//! mark it writes is an index into a table kept per function, whose entries name a file by its number in the DWARF
//! line program. Upstream reads that table back only when it writes DWARF from compiled code. Here the tables of
//! all functions of a unit are joined into one, each file number is turned back into the file's path, and the
//! marks are renumbered to index the joined table.

use std::collections::BTreeMap;

use cranelift_codegen::ir::{Function, SourceLoc};
use rustc_codegen_cranelift::debuginfo::{DebugContext, FunctionDebugContext};
use rustc_middle::ty::TyCtxt;
use rustc_span::{Pos, SourceFileAndLine, Span};

/// One entry of the table. Line and column count from 1, the column in UTF-8 bytes; both are 0 for a position
/// the compiler could not place in its file.
#[derive(Clone, Copy, Debug)]
pub struct Location {
    pub file: u32,
    pub line: u32,
    pub column: u32,
}

/// The files and locations of one unit, in the order its functions were lowered.
#[derive(Debug, Default)]
pub struct LocationTable {
    files: Vec<String>,
    locations: Vec<Location>,
    /// Where each function is defined: its symbol name to an entry of `locations`.
    definitions: BTreeMap<String, u32>,
}

impl LocationTable {
    pub fn files(&self) -> &[String] {
        &self.files
    }

    pub fn locations(&self) -> &[Location] {
        &self.locations
    }

    /// The entry that holds where the function with this symbol name is defined, when the unit says.
    pub fn definition(&self, symbol_name: &str) -> Option<u32> {
        self.definitions.get(symbol_name).copied()
    }

    /// Adds where a function is defined as one more entry, which no instruction's mark refers to.
    ///
    /// Line and column are worked out as upstream's backend does for an instruction
    /// (`DebugContext::get_span_loc`): the column counts UTF-8 bytes from 1.
    pub fn define(&mut self, tcx: TyCtxt<'_>, symbol_name: &str, definition: Span) {
        let (source_file, line, column) = match tcx.sess.source_map().lookup_line(definition.lo()) {
            Ok(SourceFileAndLine { sf: source_file, line }) => {
                let column = source_file.relative_position(definition.lo()) - source_file.lines()[line];
                (source_file, u32::try_from(line).unwrap_or(u32::MAX - 1) + 1, column.to_u32() + 1)
            }
            Err(source_file) => (source_file, 0, 0),
        };
        let file = self.file(source_file.name.prefer_remapped_unconditionally().to_string());

        let entry = u32::try_from(self.locations.len()).unwrap();
        self.locations.push(Location { file, line, column });
        self.definitions.insert(symbol_name.to_owned(), entry);
    }

    fn file(&mut self, path: String) -> u32 {
        let known = self.files.iter().position(|file| *file == path);
        let index = known.unwrap_or_else(|| {
            self.files.push(path);
            self.files.len() - 1
        });
        u32::try_from(index).unwrap()
    }

    /// Moves one function's locations to the end of the table and renumbers the marks on its instructions.
    ///
    /// The function's own entry `i` becomes table entry `first + i`. Cranelift stores a mark relative to the first
    /// mark the function was ever given, and one relative value is reserved for "no location", so `first` is kept
    /// at or above that first mark: then no renumbered mark can land on the reserved value. The gap this can
    /// leave in the table is filled with copies of the function's first entry, which nothing refers to.
    pub fn adopt(
        &mut self,
        tcx: TyCtxt<'_>,
        debug_context: &DebugContext,
        function_locations: &FunctionDebugContext,
        function: &mut Function,
    ) {
        let source_map = tcx.sess.source_map();
        let mut entries = Vec::with_capacity(function_locations.source_loc_set.len());
        for (file_id, line, column) in &function_locations.source_loc_set {
            let created = debug_context.created_files.iter().find(|(_, created_id)| *created_id == file_id);
            let (stable_id, _hash) = created.expect("a location names a file the debug context created").0;
            let source_file = source_map.source_file_by_stable_id(*stable_id);
            let path = source_file.expect("the source map holds every file a location names").name.prefer_remapped_unconditionally().to_string();
            entries.push(Location {
                file: self.file(path),
                line: u32::try_from(*line).unwrap_or(u32::MAX),
                column: u32::try_from(*column).unwrap_or(u32::MAX),
            });
        }
        let Some(filler) = entries.first().copied() else { return };

        let base = function.params.base_srcloc();
        let lowest_safe_first = if base.is_default() { 0 } else { base.bits() };
        while u32::try_from(self.locations.len()).unwrap() < lowest_safe_first {
            self.locations.push(filler);
        }
        let first = u32::try_from(self.locations.len()).unwrap();
        self.locations.extend(entries);

        let instructions: Vec<_> =
            function.layout.blocks().flat_map(|block| function.layout.block_insts(block)).collect();
        for instruction in instructions {
            let mark = function.srcloc(instruction);
            if !mark.is_default() {
                function.set_srcloc(instruction, SourceLoc::new(first + mark.bits()));
            }
        }
    }
}
