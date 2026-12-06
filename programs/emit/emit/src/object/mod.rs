//! Turning a decoded unit into a relocatable WASM object.
//!
//! The unit is replayed, in the order a Cranelift frontend would produce it, into `clif-to-wasm`'s implementation of
//! `cranelift_module::Module`: every symbol is declared, then data objects and functions are defined. That module
//! runs Cranelift's verifier and mid-end as the unit's flags ask, lowers each function to WASM and writes the object.
//! When the flags ask for optimisation, each function first takes in the bodies of the small functions of the unit
//! it calls directly (`inline.rs`), so that the mid-end works across those calls, and then its confined frame slots
//! become SSA values (`promote.rs`), which the mid-end has no pass for.

mod bounds_fold;
mod custom_section;
mod data;
mod debug;
mod error;
mod function;
mod initialisers;
mod inline;
mod leb;
mod loop_idiom;
mod promote;
mod sections;
mod settings;
mod symbols;

pub use error::EmitError;

use crate::result::Refusal;
use crate::unit_ir::{SymbolKind, UnitIr};
use clif_to_wasm::AddressType;
use clif_to_wasm::object_module::{ObjectOptions, WasmObjectModule, frontend_isa};
use cranelift_codegen::settings::OptLevel;
use cranelift_module::Module;
use data::Placed;
use function::Optimisation;
use inline::Inlinable;
use std::collections::BTreeMap;

/// The WASM features the object declares in its `target_features` section: the ones the lowering may use, which
/// are also the ones LLVM declares for the generic WASM processor.
const DECLARED_FEATURES: &[&str] = &[
    "bulk-memory",
    "bulk-memory-opt",
    "call-indirect-overlong",
    "multivalue",
    "mutable-globals",
    "nontrapping-fptoint",
    "reference-types",
    "sign-ext",
];

/// Emits the unit as one relocatable WASM object, or says why not.
///
/// The reasons list every data object and function that could not be defined, not only the first, in symbol-table
/// order. A reason with no symbol refuses the unit as a whole, and is then the only one.
pub fn emit_object(unit: &UnitIr) -> Result<Vec<u8>, Vec<Refusal>> {
    let whole_unit = |error: EmitError| vec![refusal(None, &error)];

    let version_matches = unit.cranelift_version == crate::CRANELIFT_VERSION;
    if !version_matches {
        return Err(whole_unit(EmitError::CraneliftVersion { unit: unit.cranelift_version.clone() }));
    }
    let address_type = address_type(&unit.target).map_err(whole_unit)?;
    let flags = settings::flags(&unit.flags).map_err(whole_unit)?;
    let optimising = flags.opt_level() != OptLevel::None;
    let isa = frontend_isa(flags, address_type).map_err(|error| whole_unit(EmitError::Isa(error.to_string())))?;
    let mut module = WasmObjectModule::new(isa, options(address_type, unit));
    let symbols = symbols::declare(&mut module, unit).map_err(whole_unit)?;

    let mut refusals = Vec::new();
    let mut placed = Placed::default();
    for object in &unit.data {
        if let Err(error) = data::define(&mut module, unit, &symbols, object, &mut placed) {
            refusals.push(refusal(Some(object.symbol), &error));
        }
    }
    // Every body is read before any is compiled, so that a caller can take in a callee defined after it.
    let mut prepared = Vec::with_capacity(unit.functions.len());
    for function in &unit.functions {
        match function::prepare(unit, &symbols, function) {
            Ok(one) => prepared.push((function.symbol, one)),
            Err(error) => refusals.push(refusal(Some(function.symbol), &error)),
        }
    }
    let pointer_type = match address_type {
        AddressType::I32 => cranelift_codegen::ir::types::I32,
        AddressType::I64 => cranelift_codegen::ir::types::I64,
    };
    let optimisation = match optimising {
        true => Optimisation::On {
            inlinable: Inlinable::of(prepared.iter().map(|(_, one)| one), module.isa().flags()),
            pointer_type,
            memset_id: symbols.global_function_id("memset"),
        },
        false => Optimisation::Off,
    };
    for (symbol, one) in prepared {
        if let Err(error) = function::define(&mut module, one, &optimisation) {
            refusals.push(refusal(Some(symbol), &error));
        }
    }
    if refusals.is_empty() {
        let runs = function::runs(&module, unit, &symbols);
        // The functions to call at start go in first: adding debug information can add section symbols, which the
        // symbol table reader does not take.
        let object = placed.initialisers.add_to(module.finish()).map_err(whole_unit)?;
        let mut object = debug::add(object, unit, &runs).map_err(whole_unit)?;
        placed.custom_sections.append_to(&mut object);
        return Ok(object);
    }
    refusals.sort_by_key(|refusal| refusal.symbol);
    Err(refusals)
}

/// One refusal, its message on one line as the contract asks.
fn refusal(symbol: Option<u32>, error: &EmitError) -> Refusal {
    let message = error.to_string().split_whitespace().collect::<Vec<_>>().join(" ");
    // The lowering reports no instruction with its errors, so no refusal has a location yet.
    Refusal { symbol, location: None, message }
}

/// The width of an address on the unit's target. Both targets the contract accepts have 32-bit linear memory.
fn address_type(target: &str) -> Result<AddressType, EmitError> {
    match target {
        "wasm32-unknown-unknown" | "wasm32-wasip1" => Ok(AddressType::I32),
        _ => Err(EmitError::Target { target: target.to_owned() }),
    }
}

/// How functions are lowered and what the object declares.
///
/// Multiple results go through a hidden return pointer, as LLVM's C convention for WASM does, so that an object
/// links with library code whichever compiler produced it. A function the lowering cannot compile is an error:
/// it is never replaced by a trap. An imported function whose symbol names a module is imported from that module
/// under that field name; every other import comes from `env` under its symbol name. The module has one thread
/// (threads inside a program are outside the experiment's scope, and neither the program runner nor the owner's
/// runtime has the threads proposal), so an atomic operation is written as the plain load and store it then is.
fn options(address_type: AddressType, unit: &UnitIr) -> ObjectOptions {
    let mut imports = BTreeMap::new();
    for symbol in &unit.symbols {
        if let SymbolKind::Function { import: Some(import), .. } = &symbol.kind {
            imports.insert(symbol.name.clone(), (import.module.clone(), import.field.clone()));
        }
    }

    let mut options = ObjectOptions::default();
    options.import_names = Box::new(move |name| imports.get(name).cloned());
    options.config.module.address_type = address_type;
    options.config.module.demote_multi_results = true;
    options.config.engine.threads = false;
    options.features = DECLARED_FEATURES.iter().map(|&feature| feature.to_owned()).collect();
    options.stub_unsupported = false;
    options
}
