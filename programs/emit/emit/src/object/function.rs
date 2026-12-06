//! Defining the unit's functions.

use super::EmitError;
use super::bounds_fold;
use super::inline::Inlinable;
use super::loop_idiom;
use super::promote;
use super::symbols::{Declared, Symbols};
use crate::unit_ir::{Function, FunctionEncoding, Linkage, UnitIr};
use clif_to_wasm::BodySrcLoc;
use clif_to_wasm::object_module::WasmObjectModule;
use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{self, ExternalName, LibCall, Type, UserExternalName, UserFuncName};
use cranelift_module::{FuncId, Module};
use std::collections::BTreeMap;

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
pub(super) enum Optimisation {
    /// The unit is compiled without optimisation: every body is compiled as read.
    Off,
    /// The unit is optimised: each body takes in its small callees (`inline.rs`), promotes confined frame slots
    /// (`promote.rs`), runs Cranelift's mid-end, then recognises loop idioms (`loop_idiom.rs`).
    On { inlinable: Inlinable, pointer_type: Type, memset_id: Option<FuncId> },
}

/// Compiles one prepared function, rewritten first as `optimisation` says.
///
/// A body this program rewrote is checked by Cranelift's verifier before it is compiled, whatever the unit's flags say,
/// so that a fault in the rewriting is a refusal and never a wrong module.
pub(super) fn define(
    module: &mut WasmObjectModule,
    prepared: Prepared,
    optimisation: &Optimisation,
) -> Result<(), EmitError> {
    let Prepared { name, id, body, .. } = prepared;
    let failed = |reason: String| EmitError::Function { symbol: name.clone(), reason };
    let mut context = Context::for_function(body);
    if let Optimisation::On { inlinable, pointer_type, memset_id } = optimisation {
        let inlined =
            inlinable.inline_into(id.as_u32(), &mut context).map_err(|error| failed(format!("inlining: {error}")))?;
        let promoted = promote::promote(&mut context.func);
        let pre_folded = bounds_fold::fold(&mut context.func);
        if pre_folded.branches > 0 {
            context.compute_cfg();
            context.compute_domtree();
            context
                .eliminate_unreachable_code(module.isa().flags())
                .map_err(|error| failed(format!("dead-block cleanup after bounds fold: {error}")))?;
        }
        if inlined || promoted.slots > 0 || pre_folded.any() {
            cranelift_codegen::verify_function(&context.func, module.isa())
                .map_err(|errors| failed(format!("pre-mid-end rewrites left an invalid function: {errors}")))?;
        }
        context
            .optimize(module.isa(), &mut ControlPlane::default())
            .map_err(|error| failed(format!("mid-end before loop idioms: {error}")))?;
        let post_folded = bounds_fold::fold(&mut context.func);
        if post_folded.branches > 0 {
            context.compute_cfg();
            context.compute_domtree();
            context
                .eliminate_unreachable_code(module.isa().flags())
                .map_err(|error| failed(format!("dead-block cleanup after post-mid-end bounds fold: {error}")))?;
        }
        if post_folded.any() {
            cranelift_codegen::verify_function(&context.func, module.isa())
                .map_err(|errors| failed(format!("post-mid-end bounds fold left an invalid function: {errors}")))?;
        }
        let memset_name = match memset_id {
            Some(func_id) => {
                let reference = context
                    .func
                    .declare_imported_user_function(UserExternalName::new(FUNCTION_NAMESPACE, func_id.as_u32()));
                ExternalName::user(reference)
            }
            None => ExternalName::LibCall(LibCall::Memset),
        };
        let loops = loop_idiom::rewrite(&mut context.func, *pointer_type, &memset_name);
        if loops.any() {
            cranelift_codegen::verify_function(&context.func, module.isa())
                .map_err(|errors| failed(format!("loop idiom rewrite left an invalid function: {errors}")))?;
        }
    }
    module.define_function(id, &mut context).map_err(|error| failed(describe(&error)))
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
