//! What a unit says that comes from the crate and not from the recorded module.
//!
//! Upstream's Cranelift backend has no WebAssembly target, so it never asks where an imported function comes
//! from, and it writes a unit's producer and directory straight into DWARF. Both are read from the compiler here,
//! once per crate, and attached to every unit.

use std::collections::BTreeMap;
use std::iter;

use wasm_rustc_contracts::{DebugUnit, WasmImport};
use rustc_codegen_cranelift::debuginfo;
use rustc_hir::def::DefKind;
use rustc_hir::def_id::{DefId, LOCAL_CRATE};
use rustc_middle::ty::{Instance, TyCtxt};
use rustc_session::config::DebugInfo;
use rustc_span::RemapPathScopeComponents;

use crate::program_settings;

/// The crate-wide facts every unit of one compilation carries.
pub struct CrateFacts {
    /// The WASM import module and field of each foreign function whose `extern` block names a module, by the
    /// function's symbol name. Functions of every crate in the session are here, because a unit may call a
    /// library's import directly.
    pub imports: BTreeMap<String, WasmImport>,
    /// Fixed when the options are read: `None` says the crate is compiled without debug information.
    pub debug: Option<DebugUnit>,
    /// The emit program's settings the crate's options give (`program_settings.rs`), by whole name: every unit's
    /// flags carry them beside Cranelift's own.
    pub emit_settings: BTreeMap<String, String>,
}

impl CrateFacts {
    pub fn of(tcx: TyCtxt<'_>) -> CrateFacts {
        CrateFacts { imports: imports(tcx), debug: debug(tcx), emit_settings: emit_settings(tcx) }
    }
}

/// The emit program's settings among the words of `-C llvm-args`. The backend's `init` has read the same words
/// and refused a malformed one before any unit is lowered, so a refusal here is reported the same way.
fn emit_settings(tcx: TyCtxt<'_>) -> BTreeMap<String, String> {
    match program_settings::read(&tcx.sess.opts.cg.llvm_args) {
        Ok(words) => words.emit,
        Err(refusal) => tcx.dcx().fatal(refusal),
    }
}

/// As the LLVM backend decides it (`rustc_codegen_llvm/src/attributes.rs`, the `wasm-import-module` and
/// `wasm-import-name` attributes): the module from the `wasm_import_module_map` query, the field from
/// `#[link_name]` or else the item's own name.
///
/// The key is the symbol name because that is all upstream's backend passes on when it declares an import. On a
/// WebAssembly target rustc mangles the symbol of a foreign item that names a module, so that two modules can
/// each import a field of one name; the key is therefore unique where it matters.
fn imports(tcx: TyCtxt<'_>) -> BTreeMap<String, WasmImport> {
    let mut imports = BTreeMap::new();
    if !tcx.sess.target.is_like_wasm {
        return imports;
    }

    for krate in iter::once(LOCAL_CRATE).chain(tcx.crates(()).iter().copied()) {
        let named = tcx
            .wasm_import_module_map(krate)
            .items()
            .filter(|(item, _)| matches!(tcx.def_kind(**item), DefKind::Fn))
            .map(|(item, module)| import(tcx, *item, module))
            .into_sorted_stable_ord();
        for (symbol_name, (module, field)) in named {
            imports.insert(symbol_name, WasmImport { module, field });
        }
    }
    imports
}

/// One foreign function as symbol name, then module and field.
fn import(tcx: TyCtxt<'_>, item: DefId, module: &str) -> (String, (String, String)) {
    let symbol_name = tcx.symbol_name(Instance::mono(tcx, item)).name.to_owned();
    let field = tcx.codegen_fn_attrs(item).symbol_name.unwrap_or_else(|| tcx.item_name(item));
    (symbol_name, (module.to_owned(), field.to_string()))
}

/// The producer and the compilation directory as upstream's backend writes them into `DW_AT_producer` and
/// `DW_AT_comp_dir` (`DebugContext::new`), under the same condition: any `-C debuginfo` above none.
fn debug(tcx: TyCtxt<'_>) -> Option<DebugUnit> {
    if tcx.sess.opts.debuginfo == DebugInfo::None {
        return None;
    }

    let directory = tcx.sess.source_map().working_dir().path(RemapPathScopeComponents::DEBUGINFO).to_string_lossy().into_owned();
    Some(DebugUnit { producer: debuginfo::producer(tcx.sess), directory })
}
