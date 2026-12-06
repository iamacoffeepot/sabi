//! The unit's symbol table, declared in the module.
//!
//! The unit numbers functions and data in one table; `cranelift_module` numbers them apart. `Declared` holds what
//! each unit index became.

use super::EmitError;
use crate::unit_ir::{self, SymbolKind, UnitIr};
use clif_to_wasm::object_module::WasmObjectModule;
use cranelift_codegen::ir::Signature;
use cranelift_module::{DataId, FuncId, Linkage, Module};

/// What one symbol of the unit is in the module.
#[derive(Debug, Clone)]
pub(super) enum Declared {
    Function { id: FuncId, signature: Signature },
    Data { id: DataId },
}

/// The unit's symbols by their index in the unit.
pub(super) struct Symbols<'unit> {
    unit: &'unit UnitIr,
    declared: Vec<Declared>,
}

impl Symbols<'_> {
    /// The symbol at a unit index, with its name for error messages.
    pub(super) fn get(&self, index: u32, wanted_by: impl FnOnce() -> String) -> Result<(&str, &Declared), EmitError> {
        let position = index as usize;
        match (self.unit.symbols.get(position), self.declared.get(position)) {
            (Some(symbol), Some(declared)) => Ok((&symbol.name, declared)),
            _ => Err(EmitError::NoSuchSymbol { index, wanted_by: wanted_by() }),
        }
    }

    /// The symbol a definition is for: it exists and is not an import.
    pub(super) fn defined(&self, index: u32, wanted_by: &'static str) -> Result<(&str, &Declared), EmitError> {
        let (name, declared) = self.get(index, || wanted_by.to_owned())?;
        let is_import = self.unit.symbols[index as usize].linkage == unit_ir::Linkage::Import;
        if is_import {
            return Err(EmitError::DefinesImport { symbol: name.to_owned() });
        }
        Ok((name, declared))
    }

    /// The unit index and signature of the function symbol of this name whose linkage is not local, if there is one.
    pub(super) fn global_function_id(&self, name: &str) -> Option<FuncId> {
        for (symbol, declared) in self.unit.symbols.iter().zip(&self.declared) {
            let local = symbol.linkage == unit_ir::Linkage::Local;
            if let Declared::Function { id, .. } = declared
                && symbol.name == name
                && !local
            {
                return Some(*id);
            }
        }
        None
    }

    pub(super) fn global_function(&self, name: &str) -> Option<(u32, &Signature)> {
        for (index, (symbol, declared)) in self.unit.symbols.iter().zip(&self.declared).enumerate() {
            let local = symbol.linkage == unit_ir::Linkage::Local;
            match declared {
                Declared::Function { signature, .. } if symbol.name == name && !local => {
                    return Some((index as u32, signature));
                }
                _ => {}
            }
        }
        None
    }
}

/// Declares every symbol of the unit, in table order.
pub(super) fn declare<'unit>(module: &mut WasmObjectModule, unit: &'unit UnitIr) -> Result<Symbols<'unit>, EmitError> {
    let mut declared = Vec::with_capacity(unit.symbols.len());
    for (index, symbol) in unit.symbols.iter().enumerate() {
        let linkage = linkage(symbol.linkage);
        let failed = |reason: String| EmitError::Declare { symbol: symbol.name.clone(), reason };

        let entry = match &symbol.kind {
            SymbolKind::Function { signature, .. } => {
                let signature = parse_signature(signature)
                    .map_err(|reason| EmitError::Signature { symbol: symbol.name.clone(), reason })?;
                let id = module
                    .declare_function(&symbol.name, linkage, &signature)
                    .map_err(|error| failed(error.to_string()))?;
                Declared::Function { id, signature }
            }
            SymbolKind::Data { thread_local } => {
                let writable = unit.data.iter().any(|object| object.symbol as usize == index && object.writable);
                let id = module
                    .declare_data(&symbol.name, linkage, writable, *thread_local)
                    .map_err(|error| failed(error.to_string()))?;
                Declared::Data { id }
            }
        };
        declared.push(entry);
    }
    Ok(Symbols { unit, declared })
}

fn linkage(linkage: unit_ir::Linkage) -> Linkage {
    match linkage {
        unit_ir::Linkage::Import => Linkage::Import,
        unit_ir::Linkage::Local => Linkage::Local,
        unit_ir::Linkage::Preemptible => Linkage::Preemptible,
        unit_ir::Linkage::Hidden => Linkage::Hidden,
        unit_ir::Linkage::Export => Linkage::Export,
    }
}

/// Parses a signature in Cranelift's text form, such as `(i32, i64) -> i32 system_v`.
///
/// `cranelift-reader` exposes no parser for a signature alone, so the text is read as the signature of a function
/// with an empty body, which the reader does parse.
fn parse_signature(text: &str) -> Result<Signature, String> {
    let wrapped = format!("function %signature{text} {{\nblock0:\n    trap user1\n}}\n");
    let mut functions = cranelift_reader::parse_functions(&wrapped).map_err(|error| error.to_string())?;
    match (functions.pop(), functions.is_empty()) {
        (Some(function), true) => Ok(function.signature.clone()),
        _ => Err("not one signature".to_owned()),
    }
}
