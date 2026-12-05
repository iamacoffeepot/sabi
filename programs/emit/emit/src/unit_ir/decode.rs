//! Reading a `UnitIr` artifact from its framed bytes.

use super::{
    DataContents, DataObject, DataRelocation, DebugUnit, Function, FunctionEncoding, Linkage, SourceLocation, Symbol,
    SymbolKind, UNIT_IR_TAG, UnitIr, WasmImport,
};
use crate::plain::{PlainError, Reader};
use std::fmt;

/// Why framed bytes are not a `UnitIr` artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// The first eight bytes are not the `wasm_rustc.unit_ir.v1` tag.
    WrongKind,
    Plain(PlainError),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::WrongKind => write!(out, "the input does not begin with the wasm_rustc.unit_ir.v1 tag"),
            DecodeError::Plain(error) => write!(out, "wasm_rustc.unit_ir.v1 payload: {error}"),
        }
    }
}

impl std::error::Error for DecodeError {}

impl From<PlainError> for DecodeError {
    fn from(error: PlainError) -> Self {
        DecodeError::Plain(error)
    }
}

/// Decodes the framed bytes of a `UnitIr` artifact: the kind tag, then the plain payload.
pub fn decode(framed: &[u8]) -> Result<UnitIr, DecodeError> {
    let payload = framed.strip_prefix(&UNIT_IR_TAG).ok_or(DecodeError::WrongKind)?;
    let mut reader = Reader::new(payload);
    let unit = unit(&mut reader)?;
    reader.finish()?;
    Ok(unit)
}

fn unit(reader: &mut Reader<'_>) -> Result<UnitIr, PlainError> {
    let name = reader.string("name")?.to_owned();
    let target = reader.string("target")?.to_owned();
    let cranelift_version = reader.string("cranelift_version")?.to_owned();
    let flags = reader.sequence("flags", |reader| {
        let key = reader.string("flags key")?.to_owned();
        let value = reader.string("flags value")?.to_owned();
        Ok((key, value))
    })?;
    let ascending = flags.windows(2).all(|pair| pair[0].0.as_bytes() < pair[1].0.as_bytes());
    if !ascending {
        return Err(PlainError::NotSorted { field: "flags" });
    }

    let symbols = reader.sequence("symbols", symbol)?;
    let functions = reader.sequence("functions", function)?;
    let data = reader.sequence("data", data_object)?;
    let source_files = reader.sequence("source_files", |reader| Ok(reader.string("source_files")?.to_owned()))?;
    let source_locations = reader.sequence("source_locations", |reader| {
        let file = reader.u32("source location file")?;
        let line = reader.u32("source location line")?;
        let column = reader.u32("source location column")?;
        Ok(SourceLocation { file, line, column })
    })?;
    for function in &functions {
        let outside = function.location.filter(|&index| index as usize >= source_locations.len());
        if let Some(index) = outside {
            return Err(PlainError::OutOfTable { field: "function location", index });
        }
    }
    let debug = if reader.option("debug")? {
        let producer = reader.string("debug producer")?.to_owned();
        let directory = reader.string("debug directory")?.to_owned();
        Some(DebugUnit { producer, directory })
    } else {
        None
    };

    Ok(UnitIr { name, target, cranelift_version, flags, symbols, functions, data, source_files, source_locations, debug })
}

fn symbol(reader: &mut Reader<'_>) -> Result<Symbol, PlainError> {
    let name = reader.string("symbol name")?.to_owned();
    let linkage = match reader.u32("symbol linkage")? {
        0 => Linkage::Import,
        1 => Linkage::Local,
        2 => Linkage::Preemptible,
        3 => Linkage::Hidden,
        4 => Linkage::Export,
        selector => return Err(PlainError::BadSelector { field: "symbol linkage", selector }),
    };
    let kind = match reader.u32("symbol kind")? {
        0 => {
            let signature = reader.string("symbol signature")?.to_owned();
            let import = if reader.option("symbol import")? {
                let module = reader.string("symbol import module")?.to_owned();
                let field = reader.string("symbol import field")?.to_owned();
                Some(WasmImport { module, field })
            } else {
                None
            };
            let misplaced = import.is_some() && linkage != Linkage::Import;
            if misplaced {
                return Err(PlainError::Misplaced { field: "symbol import" });
            }
            SymbolKind::Function { signature, import }
        }
        1 => SymbolKind::Data { thread_local: reader.bool("symbol thread_local")? },
        selector => return Err(PlainError::BadSelector { field: "symbol kind", selector }),
    };
    Ok(Symbol { name, linkage, kind })
}

fn function(reader: &mut Reader<'_>) -> Result<Function, PlainError> {
    let symbol = reader.u32("function symbol")?;
    let location = if reader.option("function location")? { Some(reader.u32("function location")?) } else { None };
    let encoding = match reader.u32("function encoding")? {
        0 => FunctionEncoding::ClifText,
        selector => return Err(PlainError::BadSelector { field: "function encoding", selector }),
    };
    let body = reader.bytes("function body")?.to_vec();
    Ok(Function { symbol, location, encoding, body })
}

fn data_object(reader: &mut Reader<'_>) -> Result<DataObject, PlainError> {
    let symbol = reader.u32("data symbol")?;
    let writable = reader.bool("data writable")?;
    let align_bytes = reader.u64("data align_bytes")?;
    let section = if reader.option("data section")? { Some(reader.string("data section")?.to_owned()) } else { None };
    let used = reader.bool("data used")?;
    let contents = match reader.u32("data contents")? {
        0 => DataContents::Zeros { size_bytes: reader.u64("data size_bytes")? },
        1 => DataContents::Bytes { bytes: reader.bytes("data bytes")?.to_vec() },
        selector => return Err(PlainError::BadSelector { field: "data contents", selector }),
    };
    let relocations = reader.sequence("data relocations", |reader| {
        let offset_bytes = reader.u32("relocation offset_bytes")?;
        let symbol = reader.u32("relocation symbol")?;
        let addend = reader.i64("relocation addend")?;
        Ok(DataRelocation { offset_bytes, symbol, addend })
    })?;
    let ascending = relocations.windows(2).all(|pair| pair[0].offset_bytes <= pair[1].offset_bytes);
    if !ascending {
        return Err(PlainError::NotSorted { field: "data relocations" });
    }

    Ok(DataObject { symbol, writable, align_bytes, section, used, contents, relocations })
}
