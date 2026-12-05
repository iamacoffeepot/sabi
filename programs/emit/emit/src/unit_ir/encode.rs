//! Writing a `UnitIr` artifact as its framed bytes. The emit program only reads this kind; the encoder exists for
//! the fixtures and for the round-trip test that keeps `decode` honest.

use super::{DataContents, DataObject, Function, Symbol, SymbolKind, UNIT_IR_TAG, UnitIr};
use crate::plain::Writer;

/// Encodes a `UnitIr` as framed bytes: the kind tag, then the plain payload.
///
/// `flags` must already be in ascending key order and each object's relocations in ascending offset order, as the
/// contract requires; `decode` refuses the result otherwise.
pub fn encode(unit: &UnitIr) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.raw(&UNIT_IR_TAG);
    writer.string(&unit.name);
    writer.string(&unit.target);
    writer.string(&unit.cranelift_version);
    writer.count(unit.flags.len());
    for (key, value) in &unit.flags {
        writer.string(key);
        writer.string(value);
    }

    writer.count(unit.symbols.len());
    unit.symbols.iter().for_each(|entry| symbol(&mut writer, entry));
    writer.count(unit.functions.len());
    unit.functions.iter().for_each(|entry| function(&mut writer, entry));
    writer.count(unit.data.len());
    unit.data.iter().for_each(|entry| data_object(&mut writer, entry));

    writer.count(unit.source_files.len());
    unit.source_files.iter().for_each(|path| writer.string(path));
    writer.count(unit.source_locations.len());
    for location in &unit.source_locations {
        writer.u32(location.file);
        writer.u32(location.line);
        writer.u32(location.column);
    }
    match &unit.debug {
        Some(debug) => {
            writer.bool(true);
            writer.string(&debug.producer);
            writer.string(&debug.directory);
        }
        None => writer.bool(false),
    }
    writer.finish()
}

fn symbol(writer: &mut Writer, symbol: &Symbol) {
    writer.string(&symbol.name);
    writer.u32(symbol.linkage as u32);
    match &symbol.kind {
        SymbolKind::Function { signature, import } => {
            writer.u32(0);
            writer.string(signature);
            match import {
                Some(import) => {
                    writer.bool(true);
                    writer.string(&import.module);
                    writer.string(&import.field);
                }
                None => writer.bool(false),
            }
        }
        SymbolKind::Data { thread_local } => {
            writer.u32(1);
            writer.bool(*thread_local);
        }
    }
}

fn function(writer: &mut Writer, function: &Function) {
    writer.u32(function.symbol);
    match function.location {
        Some(location) => {
            writer.bool(true);
            writer.u32(location);
        }
        None => writer.bool(false),
    }
    writer.u32(function.encoding as u32);
    writer.bytes(&function.body);
}

fn data_object(writer: &mut Writer, object: &DataObject) {
    writer.u32(object.symbol);
    writer.bool(object.writable);
    writer.u64(object.align_bytes);
    match &object.section {
        Some(section) => {
            writer.bool(true);
            writer.string(section);
        }
        None => writer.bool(false),
    }
    writer.bool(object.used);
    match &object.contents {
        DataContents::Zeros { size_bytes } => {
            writer.u32(0);
            writer.u64(*size_bytes);
        }
        DataContents::Bytes { bytes } => {
            writer.u32(1);
            writer.bytes(bytes);
        }
    }
    writer.count(object.relocations.len());
    for relocation in &object.relocations {
        writer.u32(relocation.offset_bytes);
        writer.u32(relocation.symbol);
        writer.i64(relocation.addend);
    }
}
