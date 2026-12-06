//! Functions and statics that are also defined under the symbol of a foreign item.
//!
//! An externally implementable item (`#[eii]`) declares a foreign function or static, and its users name that
//! foreign symbol. An implementation, or the item's default body, is an ordinary function or static whose
//! attributes list the foreign items it satisfies (`CodegenFnAttrs::foreign_item_symbol_aliases`), each with a
//! linkage: weak for a default, so that another crate's implementation wins at the link. Upstream's Cranelift
//! backend has nothing for it, so the foreign symbol stayed undefined and the link failed.
//!
//! For a function the LLVM path defines a second function under the foreign item's symbol that calls the first
//! (`add_function_aliases`), and so does this module, in Cranelift IR. For a static the LLVM path makes the
//! foreign symbol a second name for the same bytes (`add_static_aliases`). A unit has no second name for a data
//! object, and a second object would have a second address (rustc's test `eii/static/same_address` compares the
//! two), so the static is declared under the foreign item's symbol in place of its own
//! (`RecordingModule::declare_data` with the table `static_aliases` builds): every reference in the crate, by
//! either name, reaches the one object. The static's own symbol is then in no object, so a crate that names an
//! upstream crate's implementing static itself, and not the foreign item (rustc's test
//! `eii/static/cross_crate_def`), refers to it under the foreign item's symbol too: the table also holds every
//! implementing static of the upstream crates that its crate moved (`tcx.externally_implementable_items(cnum)`,
//! and the static's `codegen_fn_attrs` decoded from that crate's metadata).

use std::collections::BTreeMap;

use cranelift_codegen::Context;
use cranelift_codegen::ir::{Function, InstBuilder, UserFuncName};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, FuncOrDataId, Linkage, Module};
use rustc_hir::attrs::Linkage as ItemLinkage;
use rustc_hir::def::DefKind;
use rustc_hir::def_id::DefId;
use rustc_middle::mono::{MonoItem, Visibility};
use rustc_middle::ty::{Instance, TyCtxt};

use crate::module::RecordingModule;

/// Defines, for every foreign item the instance satisfies, a function under that item's symbol that calls
/// the instance. The instance is already declared in the module (`driver::predefine_mono_items`).
pub fn define_function_aliases<'tcx>(tcx: TyCtxt<'tcx>, module: &mut RecordingModule, instance: Instance<'tcx>) {
    let attributes = tcx.codegen_instance_attrs(instance.def);
    if attributes.foreign_item_symbol_aliases.is_empty() {
        return;
    }

    let aliasee_name = tcx.symbol_name(instance).name;
    let Some(FuncOrDataId::Func(aliasee)) = module.get_name(aliasee_name) else {
        tcx.dcx().span_bug(tcx.def_span(instance.def_id()), format!("`{aliasee_name}` is not a declared function"));
    };

    for &(alias, linkage, visibility) in &attributes.foreign_item_symbol_aliases {
        let alias_name = tcx.symbol_name(Instance::mono(tcx, alias)).name;
        let linkage = alias_linkage(tcx, alias, linkage, visibility);
        define_forwarding_function(module, alias_name, linkage, aliasee);
    }
}

/// A static of the crate that is declared under a foreign item's symbol, with this linkage, in place of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticAlias {
    pub symbol: String,
    pub linkage: Linkage,
}

/// Every static that is declared under a foreign item's symbol in place of its own, by its own symbol: the
/// crate's own, from all of its codegen units (a unit that only refers to such a static must reach the same
/// object as the unit that defines it), and the upstream crates' implementing statics, which their crates
/// declared the same way, so that a reference to one by its own name reaches that object too.
pub fn static_aliases(tcx: TyCtxt<'_>) -> BTreeMap<String, StaticAlias> {
    let mut aliases = BTreeMap::new();
    for unit in tcx.collect_and_partition_mono_items(()).codegen_units {
        for item in unit.items().keys() {
            let MonoItem::Static(def_id) = *item else { continue };
            add_static_alias(tcx, &mut aliases, def_id);
        }
    }
    for &crate_number in tcx.crates(()) {
        for (_declaration, implementations) in tcx.externally_implementable_items(crate_number).values() {
            for &implementation in implementations.keys() {
                let is_static = matches!(tcx.def_kind(implementation), DefKind::Static { .. });
                if is_static {
                    add_static_alias(tcx, &mut aliases, implementation);
                }
            }
        }
    }
    aliases
}

/// Adds the static's foreign symbol to the table when its attributes give it one. An upstream static's
/// attributes are the ones its own crate computed (decoded from its metadata), so a default whose crate also
/// implements the item, and kept its own symbol there, keeps it here.
fn add_static_alias(tcx: TyCtxt<'_>, aliases: &mut BTreeMap<String, StaticAlias>, def_id: DefId) {
    let attributes = tcx.codegen_fn_attrs(def_id);
    let (alias, linkage, visibility) = match attributes.foreign_item_symbol_aliases.as_slice() {
        [] => return,
        [only] => *only,
        _ => tcx.dcx().span_fatal(
            tcx.def_span(def_id),
            "a static that satisfies more than one externally implementable item is not carried by the analyse program: a unit has no second name for a data object",
        ),
    };
    let alias = StaticAlias {
        symbol: tcx.symbol_name(Instance::mono(tcx, alias)).name.to_owned(),
        linkage: alias_linkage(tcx, alias, linkage, visibility),
    };
    aliases.insert(tcx.symbol_name(Instance::mono(tcx, def_id)).name.to_owned(), alias);
}

/// The linkage of an alias, for the pairs `rustc_codegen_ssa/src/codegen_attrs.rs` gives one: an
/// implementation is external, a default is weak, and both have default visibility. Any other pair is refused.
fn alias_linkage(tcx: TyCtxt<'_>, alias: DefId, linkage: ItemLinkage, visibility: Visibility) -> Linkage {
    match (linkage, visibility) {
        (ItemLinkage::External, Visibility::Default) => Linkage::Export,
        (ItemLinkage::WeakAny, Visibility::Default) => Linkage::Preemptible,
        _ => tcx.dcx().span_fatal(
            tcx.def_span(alias),
            format!(
                "`{}` is to be defined with {linkage:?} linkage and {visibility:?} visibility, which the analyse program does not carry",
                tcx.symbol_name(Instance::mono(tcx, alias)).name
            ),
        ),
    }
}

/// A function named `name` with the callee's signature that passes its parameters to the callee and returns
/// what it returns. A return through a pointer needs nothing of its own: the pointer is a parameter.
fn define_forwarding_function(module: &mut RecordingModule, name: &str, linkage: Linkage, callee: FuncId) {
    let signature = module.declarations().get_function_decl(callee).signature.clone();
    let alias = module.declare_function(name, linkage, &signature).unwrap();
    let mut function = Function::with_name_signature(UserFuncName::user(0, alias.as_u32()), signature);

    let frontend_config = module.target_config();
    let mut builder_context = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut function, &mut builder_context);
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    builder.seal_block(entry);

    let arguments = builder.block_params(entry).to_vec();
    let callee = module.declare_func_in_func(callee, builder.func);
    let call = builder.ins().call(callee, &arguments);
    let results = builder.inst_results(call).to_vec();
    builder.ins().return_(&results);
    builder.finalize(frontend_config);

    module.define_function(alias, &mut Context::for_function(function)).unwrap();
}

#[cfg(test)]
mod tests {
    use cranelift_codegen::ir::{AbiParam, Signature, types};
    use cranelift_codegen::isa::{self, CallConv};
    use cranelift_codegen::settings;

    use super::*;

    // The bug this catches: an alias that drops a parameter or a result, or that is defined under the
    // callee's own linkage. A default must be weak, or a second crate's implementation is a duplicate symbol.
    #[test]
    fn a_forwarding_function_passes_every_parameter_and_result_and_keeps_its_own_linkage() {
        let flags = settings::Flags::new(settings::builder());
        let mut module = RecordingModule::new(isa::lookup_by_name("pulley32").unwrap().finish(flags).unwrap());
        let mut signature = Signature::new(CallConv::SystemV);
        signature.params.extend([AbiParam::new(types::I32), AbiParam::new(types::I64)]);
        signature.returns.push(AbiParam::new(types::I64));
        let callee = module.declare_function("default_body", Linkage::Export, &signature).unwrap();

        define_forwarding_function(&mut module, "foreign_item", Linkage::Preemptible, callee);

        let Some(FuncOrDataId::Func(alias)) = module.get_name("foreign_item") else { panic!("no alias") };
        assert_eq!(module.declarations().get_function_decl(alias).linkage, Linkage::Preemptible);
        let (defined, function) = &module.functions()[0];
        assert_eq!(*defined, alias);
        let text = function.display().to_string();
        assert!(text.contains("call fn0(v0, v1)"), "{text}");
        assert!(text.contains("return v2"), "{text}");
    }

    // The bug this catches: a static that satisfies a foreign item defined under its own symbol (the foreign
    // symbol is then undefined at the link), or a reference by one of its two names that reaches a second object
    // (two addresses for one static, which rustc's `eii/static/same_address` compares).
    #[test]
    fn a_static_with_an_alias_is_one_data_object_under_the_foreign_symbol() {
        let flags = settings::Flags::new(settings::builder());
        let mut module = RecordingModule::new(isa::lookup_by_name("pulley32").unwrap().finish(flags).unwrap());
        let alias = StaticAlias { symbol: "foreign_static".to_owned(), linkage: Linkage::Export };
        module.set_static_aliases(BTreeMap::from([("implementing_static".to_owned(), alias)]));

        let referenced = module.declare_data("implementing_static", Linkage::Import, false, false).unwrap();
        let defined = module.declare_data("implementing_static", Linkage::Local, true, false).unwrap();
        let through_foreign_item = module.declare_data("foreign_static", Linkage::Import, false, false).unwrap();

        assert_eq!(referenced, defined);
        assert_eq!(through_foreign_item, defined);
        assert_eq!(module.declarations().get_data_decl(defined).linkage, Linkage::Export);
        assert!(module.get_name("implementing_static").is_none());
    }
}
