//! Turning a decoded unit into a relocatable WASM object.
//!
//! The unit is replayed, in the order a Cranelift frontend would produce it, into `clif-to-wasm`'s implementation of
//! `cranelift_module::Module`: every symbol is declared, then data objects and functions are defined. That module
//! runs Cranelift's verifier when the unit's flags ask, lowers each function to WASM and writes the object.
//! When the flags ask for optimisation, each function first goes through the steps of `pipeline.rs`, in its order:
//! this program's own passes and Cranelift's mid-end, each of which the unit's flags can turn off alone
//! (`switches.rs`).

mod arms;
mod bounds_fold;
mod columns;
mod const_loads;
mod counted_fill;
mod custom_section;
mod data;
mod debug;
mod diamonds;
mod elf;
mod error;
mod function;
mod hoist;
mod initialisers;
mod inline;
#[cfg(test)]
mod interpret;
mod leb;
mod left;
mod load_cse;
mod loop_idiom;
mod loop_opt;
mod narrow_i128;
mod pipeline;
mod promote;
mod scratch;
mod sections;
mod settings;
mod slp;
mod sroa;
mod switches;
mod symbols;
mod thread;
mod unroll;
mod wide_compare;

pub use error::EmitError;
pub use left::{After, SlotLeft, bodies, slots_left};

use crate::guard::FunctionFallback;
use crate::result::Refusal;
use crate::unit_ir::{SymbolKind, UnitIr};
use clif_to_wasm::AddressType;
use clif_to_wasm::object_module::{ObjectOptions, WasmObjectModule, frontend_isa};
use cranelift_codegen::isa::TargetIsa;
use cranelift_codegen::settings::OptLevel;
use data::Placed;
use function::Optimisation;
use inline::Inlinable;
use pipeline::Unit;
use scratch::Scratch;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use switches::{Switch, Switches};
use symbols::{Declared, Symbols};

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
    emit_object_with_fallbacks(unit, &mut Vec::new())
}

/// As [`emit_object`], and adds to `fallbacks` each time a function was compiled without optional passes
/// (`guard.rs`), in the unit's order. A unit with fallbacks is emitted all the same.
pub fn emit_object_with_fallbacks(
    unit: &UnitIr,
    fallbacks: &mut Vec<FunctionFallback>,
) -> Result<Vec<u8>, Vec<Refusal>> {
    let whole_unit = |error: EmitError| vec![refusal(None, &error)];

    let version_matches = unit.cranelift_version == crate::CRANELIFT_VERSION;
    if !version_matches {
        return Err(whole_unit(EmitError::CraneliftVersion { unit: unit.cranelift_version.clone() }));
    }
    if unit.target.starts_with("x86_64-") {
        return elf::emit_object(unit);
    }
    let address_type = address_type(&unit.target).map_err(whole_unit)?;
    let settings = settings::read(&unit.flags).map_err(whole_unit)?;
    let optimising = settings.shared.opt_level() != OptLevel::None;
    let no_isa = |error: cranelift_codegen::CodegenError| whole_unit(EmitError::Isa(error.to_string()));
    let pass_isa = frontend_isa(settings.shared, address_type).map_err(no_isa)?;
    let lowering_isa = frontend_isa(settings.lowering, address_type).map_err(no_isa)?;
    let mut module = WasmObjectModule::new(lowering_isa, options(address_type, unit, settings.switches));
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
    let addressed = addressed_in_data(unit, &symbols);
    let optimisation = match optimising {
        true => {
            // One scratch for the unit: the inliner cleans the callees in it, then each body takes it in turn.
            let mut scratch = Scratch::default();
            let inlinable = inlinable(&prepared, &addressed, &*pass_isa, settings.switches, &mut scratch);
            Optimisation::On(Box::new(Unit {
                isa: &*pass_isa,
                switches: settings.switches,
                inlinable,
                scratch: RefCell::new(scratch),
                pointer_type,
                memset_id: symbols.global_function_id("memset"),
                memcmp_id: symbols.global_function_id("memcmp"),
                const_data: const_loads::ReadOnlyData::from_unit(unit, &symbols),
            }))
        }
        false => Optimisation::Off,
    };
    // Every body goes through the inlining step before any is compiled, so that a local function whose every call
    // was taken in is not compiled at all.
    let mut taken_in = Vec::with_capacity(prepared.len());
    for (symbol, one) in prepared {
        match function::take_in(one, &optimisation) {
            Ok(one) => taken_in.push((symbol, one)),
            Err(error) => refusals.push(refusal(Some(symbol), &error)),
        }
    }
    let uncalled = function::uncalled(&taken_in, &addressed, &optimisation);
    let mut tables = data::Tables::default();
    for (symbol, one) in taken_in {
        let defined = match uncalled.contains(&one.id()) {
            true => function::define_uncalled(&mut module, one),
            false => function::define(&mut module, one, &optimisation, &mut tables),
        };
        match defined {
            Ok(found) => fallbacks.extend(found),
            Err(error) => refusals.push(refusal(Some(symbol), &error)),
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

/// The unit's functions that may be taken into their callers: none when the unit turned inlining off, so that
/// no body is read and cleaned for a step that will not run.
fn inlinable(
    prepared: &[(u32, function::Prepared)],
    addressed: &BTreeSet<u32>,
    isa: &dyn TargetIsa,
    switches: Switches,
    scratch: &mut Scratch,
) -> Inlinable {
    let candidates = prepared.iter().map(|(_, one)| one).filter(|_| switches.on(Switch::Inline));
    Inlinable::of(candidates, addressed, isa.flags(), switches, scratch)
}

/// The module ids of the functions whose address some data object of the unit holds (a vtable, a function
/// pointer in a static): such a function is reached by more than its direct calls.
fn addressed_in_data(unit: &UnitIr, symbols: &Symbols<'_>) -> BTreeSet<u32> {
    let relocations = unit.data.iter().flat_map(|object| &object.relocations);
    let targets = relocations.filter_map(|relocation| symbols.get(relocation.symbol, String::new).ok());
    targets
        .filter_map(|(_, declared)| match declared {
            Declared::Function { id, .. } => Some(id.as_u32()),
            Declared::Data { .. } => None,
        })
        .collect()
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
/// Each optional part of the lowering is on unless the unit's switches turn it off; a part added to the lowering
/// gets a switch (`switches.rs`) and a line here.
///
/// Multiple results go through a hidden return pointer, as LLVM's C convention for WASM does, so that an object
/// links with library code whichever compiler produced it. A function the lowering cannot compile is an error:
/// it is never replaced by a trap. An imported function whose symbol names a module is imported from that module
/// under that field name; every other import comes from `env` under its symbol name. The module has one thread
/// (threads inside a program are outside the experiment's scope, and neither the program runner nor the owner's
/// runtime has the threads proposal), so an atomic operation is written as the plain load and store it then is.
fn options(address_type: AddressType, unit: &UnitIr, switches: Switches) -> ObjectOptions {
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
    options.config.opts.stack_values = switches.on(Switch::LowerStackValues);
    options.config.opts.coalesce = switches.on(Switch::LowerCoalesce);
    options.config.opts.use_tee = switches.on(Switch::LowerTee);
    options.config.opts.fold_offsets = switches.on(Switch::LowerFoldOffsets);
    options.config.opts.fall_through = switches.on(Switch::LowerFallThrough);
    options.config.opts.skip_empty_else = switches.on(Switch::LowerSkipEmptyElse);
    options.config.opts.trailing_return = switches.on(Switch::LowerTrailingReturn);
    options.config.opts.frame_by_reference = switches.on(Switch::LowerFrameByReference);
    options.config.opts.leaf_frames = switches.on(Switch::LowerLeafFrames);
    options.config.opts.br_table_direct = switches.on(Switch::LowerBrTableDirect);
    options.config.opts.drop_empty_if = switches.on(Switch::LowerDropEmptyIf);
    options.config.opts.small_fills = switches.on(Switch::LowerSmallFills);
    options.config.opts.const_slots = switches.on(Switch::LowerConstSlots);
    options.config.opts.splat_fills = switches.on(Switch::LowerSplatFills);
    options.config.opts.short_copies = switches.on(Switch::LowerShortCopies);
    options.config.opts.short_copies_helper = switches.on(Switch::LowerShortCopiesHelper);
    options.config.opts.short_fills = switches.on(Switch::LowerShortFills);
    options.config.opts.const_loads = switches.on(Switch::LowerConstLoads);
    options.config.opts.unreachable_edges = switches.on(Switch::LowerUnreachableEdges);
    options.config.opts.unreachable_chains = switches.on(Switch::LowerUnreachableChains);
    options.config.opts.merge_jumps = switches.on(Switch::LowerMergeJumps);
    options.config.opts.loads_pass_loads = switches.on(Switch::LowerLoadsPassLoads);
    // Each of these three is off unless a unit names it on: it costs the machine's instructions for size or fuel
    // alone.
    options.config.opts.branch_if = switches.on(Switch::LowerBranchIf);
    options.config.opts.exit_then_arm = switches.on(Switch::LowerExitThenArm);
    options.config.opts.remat_symbols = switches.on(Switch::LowerRematSymbols);
    options.features = DECLARED_FEATURES.iter().map(|&feature| feature.to_owned()).collect();
    options.stub_unsupported = false;
    options
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::{Cause, Measure};
    use crate::unit_ir::{Function, FunctionEncoding, Linkage, Symbol};

    /// One exported function whose slot promotion makes a value, in a unit optimised under `flags`.
    fn unit_with_a_confined_slot(flags: &[(&str, &str)]) -> UnitIr {
        let body = "function u0:0(i32) -> i32 system_v {
            ss0 = explicit_slot 4, align = 4
        block0(v0: i32):
            v1 = stack_addr.i32 ss0
            store notrap v0, v1
            v2 = load.i32 notrap v1
            return v2
        }";
        let mut all_flags = vec![("opt_level".to_owned(), "speed_and_size".to_owned())];
        all_flags.extend(flags.iter().map(|&(name, value)| (name.to_owned(), value.to_owned())));
        UnitIr {
            name: "guarded".to_owned(),
            target: "wasm32-wasip1".to_owned(),
            cranelift_version: crate::CRANELIFT_VERSION.to_owned(),
            flags: all_flags,
            symbols: vec![Symbol {
                name: "confined".to_owned(),
                linkage: Linkage::Export,
                kind: SymbolKind::Function { signature: "(i32) -> i32 system_v".to_owned(), import: None },
            }],
            functions: vec![Function {
                symbol: 0,
                location: None,
                encoding: FunctionEncoding::ClifText,
                body: body.as_bytes().to_vec(),
            }],
            data: Vec::new(),
            source_files: Vec::new(),
            source_locations: Vec::new(),
            debug: None,
        }
    }

    /// Catches a function over the budget refusing its unit, its fallbacks being lost on the way out of the
    /// object, or the budget being read and then not kept: the object must be another than the one promotion
    /// gives, and each note must name the function.
    #[test]
    fn a_function_over_the_budget_is_emitted_without_the_steps_and_noted() {
        let mut none = Vec::new();
        let promoted = emit_object_with_fallbacks(&unit_with_a_confined_slot(&[]), &mut none).unwrap();
        assert_eq!(none, []);

        let mut fallbacks = Vec::new();
        let no_slots = unit_with_a_confined_slot(&[("emit.guard_stack_slots", "0")]);
        let kept = emit_object_with_fallbacks(&no_slots, &mut fallbacks).unwrap();

        assert_ne!(kept, promoted);
        assert!(!fallbacks.is_empty());
        for noted in &fallbacks {
            assert_eq!(noted.function, "confined");
            let Cause::OverBudget(excess) = &noted.fallback.cause else {
                panic!("{noted}");
            };
            assert_eq!((excess.measure, excess.limit), (Measure::StackSlots, 0));
        }
        let passes: Vec<_> = fallbacks.iter().flat_map(|noted| &noted.fallback.passes).collect();
        assert!(passes.contains(&&"promote"), "{passes:?}");
    }
}
