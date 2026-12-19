//! Defining the unit's functions.

use super::EmitError;
use super::data::Tables;
use super::inline;
use super::pipeline::{self, Body, Unit};
use super::switches::Switch;
use super::symbols::{Declared, Symbols};
use crate::guard::FunctionFallback;
use crate::unit_ir::{Function, FunctionEncoding, Linkage, UnitIr};
use clif_to_wasm::BodySrcLoc;
use clif_to_wasm::object_module::WasmObjectModule;
use cranelift_codegen::Context;
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::{self, ExternalName, InstBuilder, UserExternalName, UserFuncName};
use cranelift_module::{FuncId, Module};
use std::collections::{BTreeMap, BTreeSet};

/// The namespaces `cranelift_module` gives a function body's names: functions in 0, data objects in 1.
const FUNCTION_NAMESPACE: u32 = 0;
const DATA_NAMESPACE: u32 = 1;

/// A namespace no unit and no module uses, to hold names while they are being renumbered.
const PARKED_NAMESPACE: u32 = u32::MAX;

/// One function of the unit, read and renamed, not yet compiled.
pub(super) struct Prepared {
    /// The function's symbol name, for errors.
    pub(super) name: String,
    pub(super) id: FuncId,
    /// Whether the linker may put another definition in this one's place (`Linkage::Preemptible`, a weak symbol):
    /// such a body is never inlined, since the call may reach another.
    pub(super) overridable: bool,
    /// Whether the symbol is local to this unit (`Linkage::Local`), so no other unit can call it.
    pub(super) local: bool,
    pub(super) body: ir::Function,
}

/// Reads one function's body and points its names at the module's ids.
pub(super) fn prepare(unit: &UnitIr, symbols: &Symbols<'_>, function: &Function) -> Result<Prepared, EmitError> {
    let (name, declared) = symbols.defined(function.symbol, "a function")?;
    let Declared::Function { id, signature } = declared else {
        return Err(EmitError::WrongKind { symbol: name.to_owned(), wanted: "a function symbol" });
    };

    let mut body = match function.encoding {
        FunctionEncoding::ClifText => read_clif_text(name, &function.body)?,
    };
    let signatures_match = body.signature == *signature;
    if !signatures_match {
        return Err(EmitError::SignatureMismatch {
            symbol: name.to_owned(),
            declared: signature.to_string(),
            body: body.signature.to_string(),
        });
    }
    bind_library_calls(name, symbols, &mut body)?;
    renumber_names(name, symbols, &mut body)?;
    body.name = UserFuncName::user(FUNCTION_NAMESPACE, id.as_u32());

    let linkage = unit.symbols[function.symbol as usize].linkage;
    let overridable = linkage == Linkage::Preemptible;
    let local = linkage == Linkage::Local;
    Ok(Prepared { name: name.to_owned(), id: *id, overridable, local, body })
}

/// Whether the unit's functions are rewritten before the lowering.
pub(super) enum Optimisation<'a> {
    /// The unit is compiled without optimisation: every body is lowered as read.
    Off,
    /// The unit is optimised: each body goes through the steps of `pipeline.rs` that the unit left on. Boxed
    /// because the unit's settings make it far larger than the other case.
    On(Box<Unit<'a>>),
}

/// One function of the unit after the inlining step, or as read when the unit is not optimised.
pub(super) struct TakenIn {
    name: String,
    /// Whether the symbol is local to this unit, as [`Prepared::local`].
    local: bool,
    body: Body,
}

impl TakenIn {
    /// The function's id in the module.
    pub(super) fn id(&self) -> u32 {
        self.body.id.as_u32()
    }
}

/// Each time the body went without steps, under the function's name.
fn fallbacks(name: &str, body: &mut Body) -> Vec<FunctionFallback> {
    let found = body.take_fallbacks().into_iter();
    found.map(|fallback| FunctionFallback { function: name.to_owned(), fallback }).collect()
}

/// Takes one prepared function through the inlining step, when `optimisation` runs it.
pub(super) fn take_in(prepared: Prepared, optimisation: &Optimisation<'_>) -> Result<TakenIn, EmitError> {
    let Prepared { name, id, local, body, .. } = prepared;

    let mut body = Body::new(id, body);
    if let Optimisation::On(unit) = optimisation {
        let taken = body.with_scratch(unit, |body| pipeline::take_in(unit, body));
        taken.map_err(|reason| EmitError::Function { symbol: name.clone(), reason })?;
    }
    Ok(TakenIn { name, local, body })
}

/// The unit-local functions that nothing in the unit reaches once every body has been through the inlining step:
/// no body that is compiled calls them, tail-calls them or takes their address, and no data object of the unit
/// holds their address (`addressed`). Their callers took every call in, so compiling them is work the linker
/// throws away. Empty when the unit is not optimised or turns `drop_uncalled` off.
pub(super) fn uncalled(
    functions: &[(u32, TakenIn)],
    addressed: &BTreeSet<u32>,
    optimisation: &Optimisation<'_>,
) -> BTreeSet<u32> {
    let dropping = match optimisation {
        Optimisation::On(unit) => unit.switches.on(Switch::DropUncalled),
        Optimisation::Off => false,
    };
    if !dropping {
        return BTreeSet::new();
    }
    let bodies = functions.iter().map(|(_, function)| (function.id(), function.local, function.body.function()));
    inline::uncalled(bodies, addressed)
}

/// Compiles one function after the inlining step, through the steps after it as `optimisation` says.
///
/// The module only lowers: its flags have no optimisation level (`settings.rs`), so the mid-end runs where
/// `pipeline.rs` places it and nowhere else. The lookup tables the steps wrote are defined in `tables`, and what is
/// returned is each time the function went without steps.
pub(super) fn define(
    module: &mut WasmObjectModule,
    taken_in: TakenIn,
    optimisation: &Optimisation<'_>,
    tables: &mut Tables,
) -> Result<Vec<FunctionFallback>, EmitError> {
    let TakenIn { name, mut body, .. } = taken_in;
    match optimisation {
        // The steps and the lowering work in the unit's scratch, one after the other.
        Optimisation::On(unit) => body.with_scratch(unit, |body| {
            let stepped = pipeline::after_take_in(unit, body);
            let stepped = stepped.map_err(|reason| EmitError::Function { symbol: name.clone(), reason });
            stepped.and_then(|()| lower(module, &name, body, tables))
        })?,
        Optimisation::Off => lower(module, &name, &mut body, tables)?,
    }
    Ok(fallbacks(&name, &mut body))
}

/// Defines the lookup tables the steps wrote for the body, then lowers the body into the module.
fn lower(module: &mut WasmObjectModule, name: &str, body: &mut Body, tables: &mut Tables) -> Result<(), EmitError> {
    let failed = |reason: String| EmitError::Function { symbol: name.to_owned(), reason };
    // A lookup table the steps wrote is data of the object from here on, and the body names it as any other.
    for table in body.take_tables() {
        let data = tables.define(module, &table).map_err(|reason| failed(format!("lookup table: {reason}")))?;
        let module_name = UserExternalName::new(DATA_NAMESPACE, data.as_u32());
        body.func().params.reset_user_func_name(table.name, module_name);
    }
    let id = body.id;
    module.define_function(id, body.context()).map_err(|error| failed(describe(&error)))
}

/// Defines a function [`uncalled`] found as one trap, so that its symbol stays defined for the object's symbol
/// table and its debug information while none of its body is compiled. Nothing calls it and the linker drops it.
/// What is returned is each time the function went without the inlining step.
pub(super) fn define_uncalled(
    module: &mut WasmObjectModule,
    taken_in: TakenIn,
) -> Result<Vec<FunctionFallback>, EmitError> {
    let TakenIn { name, mut body, .. } = taken_in;
    let function = body.function();
    let mut trap = ir::Function::with_name_signature(function.name.clone(), function.signature.clone());
    let entry = trap.dfg.make_block();
    for parameter in &function.signature.params {
        trap.dfg.append_block_param(entry, parameter.value_type);
    }
    trap.layout.append_block(entry);
    FuncCursor::new(&mut trap).at_bottom(entry).ins().trap(ir::TrapCode::unwrap_user(1));

    let id = body.id;
    let mut context = Context::for_function(trap);
    let failed = |error| EmitError::Function { symbol: name.clone(), reason: describe(&error) };
    module.define_function(id, &mut context).map_err(failed)?;
    Ok(fallbacks(&name, &mut body))
}

/// A run of one function's code, and the unit's source location of the instruction it was lowered from.
pub(super) struct Run {
    /// From the start of the function as debug information counts it: its entry in the code section after the
    /// size field. The run ends where the next one starts.
    pub(super) offset_bytes: u32,
    /// Index into the unit's `source_locations`: the `@XXXXXXXX` of the instruction. `None` means the instruction
    /// had none.
    pub(super) location: Option<u32>,
}

/// For each function of the unit, in the unit's order, where the code of each of its instructions landed. The
/// lowering reports this (patch 0003 to it); a function it did not define has no runs.
pub(super) fn runs(module: &WasmObjectModule, unit: &UnitIr, symbols: &Symbols<'_>) -> Vec<Vec<Run>> {
    let reported: BTreeMap<u32, &[BodySrcLoc]> =
        module.function_srclocs().iter().map(|(id, runs)| (id.as_u32(), runs.as_slice())).collect();

    let mut all = Vec::with_capacity(unit.functions.len());
    for function in &unit.functions {
        let id = match symbols.defined(function.symbol, "a function") {
            Ok((_, Declared::Function { id, .. })) => Some(id.as_u32()),
            _ => None,
        };
        let of_function = id.and_then(|id| reported.get(&id)).copied().unwrap_or_default();
        let runs = of_function.iter().map(|run| {
            let location = if run.srcloc.is_default() {
                None
            } else {
                Some(run.srcloc.bits())
            };
            Run { offset_bytes: run.offset, location }
        });
        all.push(runs.collect());
    }
    all
}

/// Reads a body in Cranelift's text form: exactly one function.
fn read_clif_text(symbol: &str, body: &[u8]) -> Result<ir::Function, EmitError> {
    let failed = |reason: String| EmitError::Body { symbol: symbol.to_owned(), reason };
    let text = std::str::from_utf8(body).map_err(|error| failed(error.to_string()))?;
    let mut functions = cranelift_reader::parse_functions(text).map_err(|error| failed(error.to_string()))?;
    match (functions.pop(), functions.is_empty()) {
        (Some(function), true) => Ok(function),
        (None, _) => Err(failed("no function".to_owned())),
        (Some(_), false) => Err(failed("more than one function".to_owned())),
    }
}

/// Points each call of one of Cranelift's own library functions (a libcall: `%Memcpy`, which a frontend's
/// `call_memcpy` writes) at the unit's symbol of that function's name, when the unit has one that is not local.
///
/// An object names a global symbol once, and `rust-lld` refuses one that names it twice (`duplicate symbol name
/// memcpy`). The lowering gives a libcall a symbol of its own, so a unit that defines or imports `memcpy` and also
/// copies through the libcall would name it twice: `compiler_builtins` built by rustc 1.99.0 has such a unit. LLVM's
/// object writer keeps one symbol for a name, so there the call reaches that same `memcpy`, and so it does here. A
/// local symbol of the name is another function, which the libcall does not mean, and is left alone. The names are
/// Cranelift's default ones, which are the lowering's (`ObjectOptions::default`, `mod.rs`).
fn bind_library_calls(symbol: &str, symbols: &Symbols<'_>, body: &mut ir::Function) -> Result<(), EmitError> {
    let library_names = cranelift_module::default_libcall_names();

    let mut bound = Vec::new();
    for (reference, external) in body.dfg.ext_funcs.iter() {
        let ExternalName::LibCall(libcall) = external.name else {
            continue;
        };
        let callee = library_names(libcall);
        let Some((index, declared)) = symbols.global_function(&callee) else {
            continue;
        };
        let called_as = &body.dfg.signatures[external.signature];
        let same_types = same_value_types(called_as, declared);
        if !same_types {
            return Err(EmitError::LibraryCall {
                symbol: symbol.to_owned(),
                callee,
                called_as: called_as.to_string(),
                declared: declared.to_string(),
            });
        }
        bound.push((reference, index));
    }

    for (reference, index) in bound {
        let name = body.declare_imported_user_function(UserExternalName::new(FUNCTION_NAMESPACE, index));
        body.dfg.ext_funcs[reference].name = ExternalName::user(name);
    }
    Ok(())
}

/// Whether two signatures take and give values of the same types, which is all a WASM function type holds.
fn same_value_types(one: &ir::Signature, other: &ir::Signature) -> bool {
    let types = |params: &[ir::AbiParam]| params.iter().map(|param| param.value_type).collect::<Vec<_>>();
    let same_params = types(&one.params) == types(&other.params);
    let same_returns = types(&one.returns) == types(&other.returns);
    same_params && same_returns
}

/// Rewrites each `u0:N` of the body, a unit symbol index, to the name `cranelift_module` uses for that symbol.
///
/// The names move through a parked namespace first: a unit index and a module id are different numberings of the
/// same namespace, so rewriting in place could give two names the same value halfway through.
fn renumber_names(symbol: &str, symbols: &Symbols<'_>, body: &mut ir::Function) -> Result<(), EmitError> {
    let references: Vec<_> =
        body.params.user_named_funcs().iter().map(|(reference, name)| (reference, name.clone())).collect();

    let mut renumbered = Vec::with_capacity(references.len());
    for (reference, name) in &references {
        let in_unit_namespace = name.namespace == FUNCTION_NAMESPACE;
        if !in_unit_namespace {
            return Err(EmitError::Namespace { symbol: symbol.to_owned(), namespace: name.namespace });
        }
        let (_, declared) = symbols.get(name.index, || format!("the body of `{symbol}`"))?;
        let module_name = match declared {
            Declared::Function { id, .. } => UserExternalName::new(FUNCTION_NAMESPACE, id.as_u32()),
            Declared::Data { id } => UserExternalName::new(DATA_NAMESPACE, id.as_u32()),
        };
        renumbered.push((*reference, module_name));
    }

    for (position, (reference, _)) in references.iter().enumerate() {
        body.params.reset_user_func_name(*reference, UserExternalName::new(PARKED_NAMESPACE, position as u32));
    }
    for (reference, module_name) in renumbered {
        body.params.reset_user_func_name(reference, module_name);
    }
    Ok(())
}

/// A module error with the verifier's findings spelled out, which its own `Display` leaves at a count.
fn describe(error: &cranelift_module::ModuleError) -> String {
    use cranelift_codegen::CodegenError;
    use cranelift_module::ModuleError;
    match error {
        ModuleError::Compilation(CodegenError::Verifier(errors)) => format!("verifier: {errors}"),
        ModuleError::Compilation(error) => format!("{error}"),
        error => format!("{error}"),
    }
}
