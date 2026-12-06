//! Lowers one codegen unit, or the allocator shim, into a recorded module.
//!
//! This is the hole the visibility patch on upstream's Cranelift backend cuts: the per-item
//! lowering is upstream's, called here with a recording module where upstream's own driver
//! passes an object file writer.

use cranelift_codegen::Context;
use cranelift_codegen::ir::Function;
use rustc_ast::expand::allocator::AllocatorMethod;
use rustc_codegen_cranelift::debuginfo::{DebugContext, TypeDebugContext};
use rustc_codegen_cranelift::{allocator, base, constant, driver, main_shim};
use rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags;
use rustc_middle::mono::MonoItem;
use rustc_middle::ty::TyCtxt;
use rustc_span::Symbol;

use crate::aliases;
use crate::assembly;
use crate::locations::LocationTable;
use crate::module::RecordingModule;
use crate::target;

/// Lowers every item of the named codegen unit.
pub fn lower_unit(tcx: TyCtxt<'_>, cgu_name: Symbol) -> RecordingModule {
    let _timer = tcx.prof.generic_activity_with_arg("codegen cgu", cgu_name.as_str());

    let cgu = tcx.codegen_unit(cgu_name);
    let mono_items = cgu.items_in_deterministic_order(tcx);

    let isa = target::frontend_isa(tcx.sess);
    // Upstream gives instructions source locations only while a debug context exists, and it exists only when
    // the options ask for debug information. Its DWARF is not used: only the locations are read back.
    let mut debug_context = DebugContext::new(tcx, &*isa, false, cgu_name.as_str());
    let mut module = RecordingModule::new(isa);
    module.set_static_aliases(aliases::static_aliases(tcx));
    let mut type_dbg = TypeDebugContext::default();
    let mut codegened_functions = Vec::new();
    let mut definitions = Vec::new();
    driver::predefine_mono_items(tcx, &mut module, &mono_items);
    for (mono_item, _item_data) in mono_items {
        match mono_item {
            MonoItem::Fn(instance) => {
                let flags = tcx.codegen_instance_attrs(instance.def).flags;
                if flags.contains(CodegenFnAttrFlags::NAKED) {
                    tcx.dcx().span_fatal(
                        tcx.def_span(instance.def_id()),
                        "naked functions are not carried by the analyse program yet: a unit of Cranelift IR has no place for assembly text",
                    );
                }
                let codegened_function = base::codegen_fn(
                    tcx,
                    cgu.name(),
                    debug_context.as_mut(),
                    &mut type_dbg,
                    Function::new(),
                    &mut module,
                    instance,
                );
                codegened_functions.push(codegened_function);
                aliases::define_function_aliases(tcx, &mut module, instance);
                definitions.push((tcx.symbol_name(instance).name, tcx.def_span(instance.def_id())));
            }
            MonoItem::Static(def_id) => {
                constant::codegen_static(tcx, &mut module, def_id);
            }
            // The definition of the WASM exception tag is carried as nothing: team emit defines the tag in
            // every object that throws (assembly.rs).
            MonoItem::GlobalAsm(item_id) if assembly::only_defines_exception_tag(tcx, item_id) => {}
            MonoItem::GlobalAsm(item_id) => {
                tcx.dcx().span_fatal(
                    tcx.def_span(item_id.owner_id),
                    "`global_asm!` is not carried by the analyse program yet: a unit of Cranelift IR has no place for assembly text",
                );
            }
        }
    }
    main_shim::maybe_create_entry_wrapper(tcx, &mut module, false, cgu.is_primary());

    let mut locations = LocationTable::default();
    for codegened_function in &mut codegened_functions {
        if let (Some(debug_context), Some(function_locations)) = (&debug_context, &codegened_function.func_debug_cx) {
            locations.adopt(tcx, debug_context, function_locations, &mut codegened_function.func);
        }
    }
    // A unit names where its functions are defined exactly when it has locations at all: with debug information.
    if debug_context.is_some() {
        for (symbol_name, definition) in definitions {
            locations.define(tcx, symbol_name, definition);
        }
    }
    module.set_locations(locations);

    // Upstream compiles each function here, and with a debug context it would also write line tables from the
    // compiled code. The recording module keeps the IR in place of compiling, so this step only moves each
    // function into the module, and no debug context is passed on: there is no compiled code to read.
    let mut cached_context = Context::new();
    let mut global_asm = String::new();
    for codegened_function in codegened_functions {
        base::compile_fn(
            &tcx.prof,
            tcx.dcx(),
            tcx.output_filenames(()),
            false,
            &mut cached_context,
            &mut module,
            None,
            &mut global_asm,
            codegened_function,
        );
    }
    if !global_asm.is_empty() {
        tcx.dcx().fatal(
            "inline assembly is not carried by the analyse program yet: a unit of Cranelift IR has no place for assembly text",
        );
    }

    module
}

/// Lowers the allocator shim: the functions that route `__rust_alloc` and its siblings.
pub fn lower_allocator(tcx: TyCtxt<'_>, methods: &[AllocatorMethod]) -> RecordingModule {
    let mut module = RecordingModule::new(target::frontend_isa(tcx.sess));
    allocator::codegen(tcx, &mut module, methods);
    module
}
