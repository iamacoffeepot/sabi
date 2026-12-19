//! What promotion leaves in memory across one unit, and why.
//!
//! [`slots_left`] takes each function of a unit through the steps of `pipeline.rs` up to a named one, as the
//! emitted object's were, and asks `promote/left.rs` what the pass would then do with every slot the body still
//! declares. It emits nothing, and the emit program never calls it: the example `slots_left` does, on a build
//! machine.

use super::function::{self, Prepared};
use super::pipeline::{self, Body, Unit};
use super::promote::{self, Between, Callee, Kept, Reason};
use super::scratch::Scratch;
use super::switches::Switch;
use super::symbols::{self, Declared};
use super::{settings, switches};
use crate::unit_ir::UnitIr;
use clif_to_wasm::AddressType;
use clif_to_wasm::object_module::{WasmObjectModule, frontend_isa};
use cranelift_codegen::ir::Function;
use cranelift_codegen::settings::OptLevel;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// The step after which the slots are counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// Promotion: what the step left, which stays in memory unless a later step frees it.
    Promotion,
    /// The first run of the mid-end: a slot the pass would take here is what a second promotion would find.
    MidEnd,
}

impl After {
    /// The steps that run after this one, which the report turns off.
    const fn later(self) -> &'static [Switch] {
        match self {
            Self::Promotion => &[
                Switch::BoundsFoldEarly,
                Switch::MidEndEarly,
                Switch::BoundsFoldLate,
                Switch::LoopIdiom,
                Switch::MidEndLate,
            ],
            Self::MidEnd => &[Switch::BoundsFoldLate, Switch::LoopIdiom, Switch::MidEndLate],
        }
    }
}

/// One slot a function still declares after the step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotLeft {
    /// The function's symbol name.
    pub function: String,
    pub slot: u32,
    pub bytes: u32,
    /// The plain loads and stores through the slot's addresses, and the ends of bulk copies at it.
    pub accesses: usize,
    /// The call instructions of the function.
    pub calls: usize,
    /// The instructions of the function.
    pub instructions: usize,
    /// The values the pass would make of the slot; zero for a slot that stays.
    pub pieces: usize,
    /// Each thing that keeps the slot in memory, as a class and a detail; empty when the pass would take it.
    pub reasons: Vec<(&'static str, String)>,
    /// For a slot that direct calls alone keep, in this order: the calls that take it as their return slot, the
    /// calls that take it as another argument, those of both that never return, those with an exception edge,
    /// its loads, its stores, the loads that repeat inside a block between calls, the same when only a return
    /// slot is written by its call, and the stores replaced inside a block. All zero for any other slot.
    pub between: [usize; 9],
}

/// The slots every function of the unit declares after the step, with what keeps each. A unit that is not
/// optimised has none; a function that is refused on the way is left out.
pub fn slots_left(unit: &UnitIr, after: After) -> Result<Vec<SlotLeft>, String> {
    let off = |switch: &Switch| (format!("{}{}", switches::PREFIX, switch.name()), switches::OFF.to_owned());
    let settings: Vec<(String, String)> = after.later().iter().map(off).collect();

    let mut rows = Vec::new();
    each_body(unit, &settings, &mut |seen: Seen<'_>| {
        let Seen { name, func, parts, callees } = seen;
        let calls = calls(func);
        let instructions = func.layout.blocks().map(|block| func.layout.block_insts(block).count()).sum();
        let between = promote::between_calls(func, parts);
        for left in promote::left_in_memory(func, parts) {
            let counted = between.get(&left.slot).copied().unwrap_or_default();
            let (pieces, reasons) = match left.kept {
                Kept::No { pieces } => (pieces, Vec::new()),
                Kept::By(reasons) => (0, reasons.into_iter().map(|reason| told(reason, callees)).collect()),
            };
            rows.push(SlotLeft {
                function: name.to_owned(),
                slot: left.slot.as_u32(),
                bytes: left.bytes,
                accesses: left.accesses,
                calls,
                instructions,
                pieces,
                reasons,
                between: counts(counted),
            });
        }
    })?;
    Ok(rows)
}

/// The text of every function of the unit whose symbol name contains `name`, as the steps leave it that the
/// unit's flags and `settings` (each a setting's full name and its value) leave on: what the example `ir_after`
/// prints, to read a pass's input or output on a real function.
pub fn bodies(unit: &UnitIr, settings: &[(String, String)], name: &str) -> Result<Vec<(String, String)>, String> {
    let mut texts = Vec::new();
    each_body(unit, settings, &mut |seen: Seen<'_>| {
        if seen.name.contains(name) {
            texts.push((seen.name.to_owned(), seen.func.display().to_string()));
        }
    })?;
    Ok(texts)
}

/// One function of a unit after the steps, as [`each_body`] shows it.
struct Seen<'a> {
    /// The function's symbol name.
    name: &'a str,
    func: &'a Function,
    /// Promotion's parts under the settings the body was taken through.
    parts: promote::Parts,
    callees: &'a Callees<'a>,
}

/// Takes each function of the unit through the steps of `pipeline.rs` that the unit's flags and `settings` leave
/// on, and shows `visit` each body. A unit that is not optimised has none; a function that is refused on the way
/// is left out.
fn each_body(unit: &UnitIr, settings: &[(String, String)], visit: &mut dyn FnMut(Seen<'_>)) -> Result<(), String> {
    let described = |error: super::EmitError| error.to_string();
    let flags: Vec<(String, String)> = unit.flags.iter().chain(settings).cloned().collect();
    let address_type = super::address_type(&unit.target).map_err(described)?;
    let settings = settings::read(&flags).map_err(described)?;
    let optimising = settings.shared.opt_level() != OptLevel::None;
    if !optimising {
        return Ok(());
    }
    let pass_isa = frontend_isa(settings.shared, address_type).map_err(|error| error.to_string())?;
    let lowering_isa = frontend_isa(settings.lowering, address_type).map_err(|error| error.to_string())?;
    let mut module = WasmObjectModule::new(lowering_isa, super::options(address_type, unit, settings.switches));
    let symbols = symbols::declare(&mut module, unit).map_err(described)?;

    let mut names: BTreeMap<u32, &str> = BTreeMap::new();
    for index in 0..unit.symbols.len() {
        if let Ok((name, Declared::Function { id, .. })) = symbols.get(index as u32, String::new) {
            names.insert(id.as_u32(), name);
        }
    }
    let functions = unit.functions.iter().filter_map(|one| function::prepare(unit, &symbols, one).ok());
    let prepared: Vec<(u32, Prepared)> = functions.map(|one| (0, one)).collect();
    let pointer_type = match address_type {
        AddressType::I32 => cranelift_codegen::ir::types::I32,
        AddressType::I64 => cranelift_codegen::ir::types::I64,
    };
    let mut scratch = Scratch::default();
    let inlinable = super::inlinable(
        &prepared,
        &super::addressed_in_data(unit, &symbols),
        &*pass_isa,
        settings.switches,
        &mut scratch,
    );
    let pipeline_unit = Unit {
        isa: &*pass_isa,
        switches: settings.switches,
        inlinable,
        scratch: RefCell::new(scratch),
        pointer_type,
        memset_id: symbols.global_function_id("memset"),
        memcmp_id: symbols.global_function_id("memcmp"),
        const_data: super::const_loads::ReadOnlyData::from_unit(unit, &symbols),
    };
    let parts = promote::Parts::of(settings.switches);
    let defined: BTreeSet<u32> = prepared.iter().map(|(_, one)| one.id.as_u32()).collect();
    let callees = Callees { names: &names, defined: &defined };

    for (_, one) in prepared {
        let Prepared { name, id, body, .. } = one;
        let mut body = Body::new(id, body);
        if pipeline::run(&pipeline_unit, &mut body).is_err() {
            continue;
        }
        visit(Seen { name: &name, func: body.func(), parts, callees: &callees });
    }
    Ok(())
}

fn counts(between: Between) -> [usize; 9] {
    [
        between.returns,
        between.arguments,
        between.never_return,
        between.unwinding,
        between.loads,
        between.stores,
        between.repeated,
        between.repeated_if_read,
        between.dead_stores,
    ]
}

fn calls(func: &Function) -> usize {
    let instructions = func.layout.blocks().flat_map(|block| func.layout.block_insts(block));
    instructions.filter(|&inst| func.dfg.insts[inst].opcode().is_call()).count()
}

/// The unit's functions by module id: the name of each, and the ones the unit defines.
struct Callees<'a> {
    names: &'a BTreeMap<u32, &'a str>,
    defined: &'a BTreeSet<u32>,
}

/// A reason as a class, which the table sums by, and a detail. A direct call's detail is where the callee is
/// defined (`same-unit` or `other-unit`), whether the call has an exception edge (`plain` or `unwinding`) and the
/// callee's symbol name, with colons between.
fn told(reason: Reason, callees: &Callees<'_>) -> (&'static str, String) {
    match reason {
        Reason::Call { callee: Callee::User { namespace: 0, index }, unwinding } => {
            let place = if callees.defined.contains(&index) {
                "same-unit"
            } else {
                "other-unit"
            };
            let edge = if unwinding {
                "unwinding"
            } else {
                "plain"
            };
            let name = match callees.names.get(&index) {
                Some(name) => (*name).to_owned(),
                None => format!("u0:{index}"),
            };
            ("call", format!("{place}:{edge}:{name}"))
        }
        Reason::Call { callee: Callee::Library(library), .. } => ("call-library", format!("%{library}")),
        Reason::Call { callee: Callee::Indirect, .. } => ("call-indirect", "-".to_owned()),
        Reason::Call { callee: Callee::User { .. } | Callee::Other, .. } => ("call-other", "-".to_owned()),
        Reason::Stored { into_frame: true } => ("stored", "into-frame".to_owned()),
        Reason::Stored { into_frame: false } => ("stored", "into-memory".to_owned()),
        Reason::Passed => ("passed", "block-parameter".to_owned()),
        Reason::Operand(opcode) => ("operand", opcode.to_string()),
        Reason::AccessOutside => ("access", "outside".to_owned()),
        Reason::AccessBigEndian => ("access", "big-endian".to_owned()),
        Reason::AccessType(ty) => ("access", ty.to_string()),
        Reason::CopyCount => ("copy", "count-not-constant".to_owned()),
        Reason::CopyBytes(bytes) => ("copy-bytes", bytes.to_string()),
        Reason::CopyOutside => ("copy", "outside".to_owned()),
        Reason::CopyResult => ("copy", "result-used".to_owned()),
        Reason::Uncut(uncut) => ("uncut", format!("{uncut:?}")),
        Reason::JumpTable => ("function", "shared-jump-table".to_owned()),
    }
}
