//! The `UnitIr` artifact: one codegen unit, stopped at Cranelift IR.
//!
//! The shape and the bytes are team harness's (`rp.unit_ir.v2` in `contracts/README.md`, the types in
//! `sabi-contracts`). This module turns a recorded module, and the few facts about the crate that the
//! module does not hold, into that type. Nothing here writes bytes.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};

use cranelift_codegen::ir::{self, UserExternalName, UserFuncName};
use cranelift_module::{
    DataDescription, DataId, FuncId, Init, Module, ModuleDeclarations, ModuleRelocTarget,
};
use sabi_contracts::{
    DataContents, DataObject, DataRelocation, Function, FunctionEncoding, Linkage, SourceLocation, Symbol,
    SymbolKind, UnitIr,
};

use crate::facts::CrateFacts;
use crate::module::RecordingModule;

/// The one namespace a unit's symbol references use.
const SYMBOL_NAMESPACE: u32 = 0;

/// `cranelift_module` puts functions in namespace 0 and data objects in namespace 1, each
/// numbered from zero. A unit has one symbol table: every function declaration first, in
/// declaration order, then every data declaration that is not written as another constant
/// (`merged_constants`), in declaration order.
struct SymbolIndex {
    /// The symbol of each data declaration, by its `DataId`: a merged constant has the symbol of
    /// the constant it is written as.
    data_symbols: Vec<u32>,
}

impl SymbolIndex {
    fn new(declarations: &ModuleDeclarations, merged: &BTreeMap<DataId, DataId>) -> Self {
        let function_count = u32::try_from(declarations.get_functions().count()).unwrap();
        let mut data_symbols = Vec::new();
        let mut next = function_count;
        for (data_id, _) in declarations.get_data_objects() {
            data_symbols.push(next);
            if !merged.contains_key(&data_id) {
                next += 1;
            }
        }
        // The constant kept may be declared after the one written as it: its symbol is known only now.
        for (data_id, kept) in merged {
            data_symbols[data_id.as_u32() as usize] = data_symbols[kept.as_u32() as usize];
        }
        SymbolIndex { data_symbols }
    }

    fn function(&self, func_id: FuncId) -> u32 {
        func_id.as_u32()
    }

    fn data(&self, data_id: DataId) -> u32 {
        self.data_symbols[data_id.as_u32() as usize]
    }

    /// The symbol a `cranelift_module` external name refers to.
    fn user(&self, namespace: u32, index: u32) -> u32 {
        match namespace {
            0 => index,
            1 => self.data_symbols[index as usize],
            _ => panic!("external name u{namespace}:{index} is in no namespace this module uses"),
        }
    }

    fn reloc_target(&self, target: &ModuleRelocTarget) -> u32 {
        match target {
            ModuleRelocTarget::User { namespace, index } => self.user(*namespace, *index),
            other => panic!("data refers to `{other}`, which is not a declared symbol"),
        }
    }
}

/// Turns a recorded module into a unit.
pub fn build(name: &str, target: &str, module: &RecordingModule, facts: &CrateFacts) -> UnitIr {
    let declarations = module.declarations();
    let merged = merged_constants(module);
    let index = SymbolIndex::new(declarations, &merged);

    let functions = module
        .functions()
        .iter()
        .map(|(func_id, function)| {
            let symbol_name = declarations.get_function_decl(*func_id).linkage_name(*func_id);
            Function {
                symbol: index.function(*func_id),
                location: module.locations().definition(&symbol_name),
                encoding: FunctionEncoding::ClifText,
                body: clif_text(&index, *func_id, function).into_bytes(),
            }
        })
        .collect();

    let mut align_bytes: BTreeMap<DataId, u64> = BTreeMap::new();
    for (data_id, description) in module.data_objects() {
        let kept = merged.get(data_id).unwrap_or(data_id);
        let align = align_bytes.entry(*kept).or_insert(1);
        *align = (*align).max(description.align.unwrap_or(1));
    }
    let data = module
        .data_objects()
        .iter()
        .filter(|(data_id, _)| !merged.contains_key(data_id))
        .map(|(data_id, description)| {
            data_object(&index, declarations, *data_id, description, align_bytes[data_id])
        })
        .collect();

    UnitIr {
        name: name.to_owned(),
        target: target.to_owned(),
        cranelift_version: cranelift_codegen::VERSION.to_owned(),
        flags: flags(module, facts),
        symbols: symbols(declarations, facts, &merged),
        functions,
        data,
        source_files: module.locations().files().to_vec(),
        source_locations: module
            .locations()
            .locations()
            .iter()
            .map(|location| SourceLocation { file: location.file, line: location.line, column: location.column })
            .collect(),
        debug: facts.debug.clone(),
    }
}

/// The anonymous constants that are written as another one, by their own `DataId`, each with the one it is
/// written as, which is never itself in the map.
///
/// The LLVM path keeps one global for each distinct constant value of a codegen unit: `static_addr_of` in
/// `rustc_codegen_llvm/src/consts.rs` looks the value up in `const_globals` before it makes a global. So two
/// promoted `&0u8`, or a byte string from a `const fn` and the same one in `main`, have one address there, and
/// rustc's own tests compare them (team suite's `constants-not-merged`). Upstream's Cranelift backend gives each
/// allocation an object of its own. Here a data object with no name that is not writable or thread-local, in no
/// named section and not `used`, with the same contents and relocations as an earlier one, is written as that one.
/// A relocation to a merged constant counts as one to the constant it is written as, so the comparison repeats
/// until nothing more merges. The object kept is aligned to the greatest alignment among those written as it,
/// as the LLVM path raises a global's alignment when the same value is asked for with a greater one.
fn merged_constants(module: &RecordingModule) -> BTreeMap<DataId, DataId> {
    let declarations = module.declarations();
    let candidates: Vec<&(DataId, DataDescription)> = module
        .data_objects()
        .iter()
        .filter(|(data_id, description)| {
            let declaration = declarations.get_data_decl(*data_id);
            let anonymous = declaration.name.is_none();
            let constant = !declaration.writable && !declaration.tls;
            #[cfg(rp_rust_before_1_100)]
            let in_a_section = description.custom_segment_section.is_some();
            #[cfg(not(rp_rust_before_1_100))]
            let in_a_section = description.custom_section.is_some();
            let plain = !in_a_section && !description.used;
            anonymous && constant && plain
        })
        .collect();

    let mut merged: BTreeMap<DataId, DataId> = BTreeMap::new();
    loop {
        let merged_before = merged.len();
        let mut first_with: HashMap<ConstantKey, DataId> = HashMap::new();
        for (data_id, description) in &candidates {
            if merged.contains_key(data_id) {
                continue;
            }
            match first_with.entry(constant_key(description, &merged)) {
                Entry::Occupied(first) => {
                    merged.insert(*data_id, *first.get());
                }
                Entry::Vacant(slot) => {
                    slot.insert(*data_id);
                }
            }
        }
        if merged.len() == merged_before {
            break;
        }
    }

    // A constant kept in one round may be merged in a later one: name the end of each chain.
    merged.keys().map(|data_id| (*data_id, written_as(*data_id, &merged))).collect()
}

/// What makes two constants one: the contents, and the relocations by offset, each target named after merging.
type ConstantKey = (Option<usize>, Vec<u8>, Vec<(u32, u32, u32, i64)>);

fn constant_key(description: &DataDescription, merged: &BTreeMap<DataId, DataId>) -> ConstantKey {
    let (zeros, bytes) = match &description.init {
        Init::Zeros { size } => (Some(*size), Vec::new()),
        Init::Bytes { contents } => (None, contents.to_vec()),
        Init::Uninitialized => (None, Vec::new()),
    };
    let target = |target: &ModuleRelocTarget| match target {
        ModuleRelocTarget::User { namespace: 1, index } => {
            (1, written_as(DataId::from_u32(*index), merged).as_u32())
        }
        ModuleRelocTarget::User { namespace, index } => (*namespace, *index),
        other => panic!("data refers to `{other}`, which is not a declared symbol"),
    };
    let functions = description.function_relocs.iter().map(|(offset, function)| {
        let (namespace, index) = target(&description.function_decls[*function]);
        (*offset, namespace, index, 0)
    });
    let data = description.data_relocs.iter().map(|(offset, global_value, addend)| {
        let (namespace, index) = target(&description.data_decls[*global_value]);
        (*offset, namespace, index, *addend)
    });
    let mut relocations: Vec<(u32, u32, u32, i64)> = functions.chain(data).collect();
    relocations.sort_unstable();
    (zeros, bytes, relocations)
}

/// The constant a data object is written as: itself, or the end of its chain of merges.
fn written_as(data_id: DataId, merged: &BTreeMap<DataId, DataId>) -> DataId {
    let mut current = data_id;
    while let Some(next) = merged.get(&current) {
        current = *next;
    }
    current
}

/// Every shared Cranelift setting as the frontend had it, defaults included, and beside them the emit program's
/// own settings the crate was compiled with. The two never share a name: a setting of emit's begins `emit.`, and
/// no Cranelift setting has a dot.
fn flags(module: &RecordingModule, facts: &CrateFacts) -> BTreeMap<String, String> {
    let shared = module.isa().flags().iter().map(|value| (value.name.to_owned(), value.value_string()));
    shared.chain(facts.emit_settings.clone()).collect()
}

fn symbols(declarations: &ModuleDeclarations, facts: &CrateFacts, merged: &BTreeMap<DataId, DataId>) -> Vec<Symbol> {
    let functions = declarations.get_functions().map(|(func_id, declaration)| {
        let name = declaration.linkage_name(func_id).into_owned();
        let linkage = linkage(declaration.linkage);
        // Only an import can come from a WASM import module; a definition of the same name is the function itself.
        let import = facts.imports.get(&name).filter(|_| linkage == Linkage::Import).cloned();
        Symbol { name, linkage, kind: SymbolKind::Function { signature: declaration.signature.to_string(), import } }
    });
    let data = declarations.get_data_objects().filter(|(data_id, _)| !merged.contains_key(data_id)).map(
        |(data_id, declaration)| Symbol {
            name: declaration.linkage_name(data_id).into_owned(),
            linkage: linkage(declaration.linkage),
            kind: SymbolKind::Data { thread_local: declaration.tls },
        },
    );
    functions.chain(data).collect()
}

fn linkage(linkage: cranelift_module::Linkage) -> Linkage {
    match linkage {
        cranelift_module::Linkage::Import => Linkage::Import,
        cranelift_module::Linkage::Local => Linkage::Local,
        cranelift_module::Linkage::Preemptible => Linkage::Preemptible,
        cranelift_module::Linkage::Hidden => Linkage::Hidden,
        cranelift_module::Linkage::Export => Linkage::Export,
    }
}

/// Prints the function with every user external name written as `u0:<symbol index>`.
fn clif_text(index: &SymbolIndex, func_id: FuncId, function: &ir::Function) -> String {
    let mut function = function.clone();
    function.name = UserFuncName::user(SYMBOL_NAMESPACE, index.function(func_id));

    let symbols: Vec<u32> = function
        .params
        .user_named_funcs()
        .values()
        .map(|name| index.user(name.namespace, name.index))
        .collect();
    for (reference, symbol) in function.params.user_named_funcs().keys().zip(&symbols) {
        function
            .params
            .reset_user_func_name(reference, UserExternalName::new(SYMBOL_NAMESPACE, *symbol));
    }

    let text = function.display().to_string();
    let has_symbol_global = function
        .global_values
        .values()
        .any(|global_value| matches!(global_value, ir::GlobalValueData::Symbol { .. }));
    let mut text = if !has_symbol_global || symbols.is_empty() {
        text
    } else {
        name_symbols_in_global_values(text, &symbols)
    };
    text.shrink_to_fit();
    text
}

/// Cranelift prints a function reference by name (`fn0 = u0:7 sig0`) but a symbol global value
/// by the function's private reference number (`gv0 = symbol colocated userextname3`), and the
/// table behind that number is not part of the text. A reader would resolve the number against
/// whatever names it happened to meet first. This rewrites each such reference to the name
/// itself, `u0:<symbol index>`, which the reader accepts in the same place.
///
/// `symbols[n]` is the symbol index behind `userextname<n>`. Stops scanning at the first `block`
/// header and returns `text` untouched without allocating when no preamble line needs rewriting.
fn name_symbols_in_global_values(text: String, symbols: &[u32]) -> String {
    use std::fmt::Write as _;

    const REFERENCE: &str = "userextname";

    let mut named: Option<String> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let declaration = line.trim_start();
        if declaration.starts_with("block") {
            break;
        }
        let is_symbol_global = declaration.starts_with("gv") && declaration.contains(" = symbol ");
        let reference_start = if is_symbol_global {
            line.find(REFERENCE)
        } else {
            None
        };
        if let Some(start) = reference_start {
            let digits_start = start + REFERENCE.len();
            let digits_len = line[digits_start..].bytes().take_while(u8::is_ascii_digit).count();
            let number: usize = line[digits_start..digits_start + digits_len]
                .parse()
                .expect("a reference number follows `userextname`");
            let out = named.get_or_insert_with(|| {
                let mut buffer = String::with_capacity(text.len());
                buffer.push_str(&text[..offset]);
                buffer
            });
            out.push_str(&line[..start]);
            let _ = write!(out, "u{SYMBOL_NAMESPACE}:{}", symbols[number]);
            out.push_str(&line[digits_start + digits_len..]);
        } else if let Some(out) = named.as_mut() {
            out.push_str(line);
        }
        offset += line.len();
    }

    match named {
        Some(mut out) => {
            out.push_str(&text[offset..]);
            out
        }
        None => text,
    }
}

fn data_object(
    index: &SymbolIndex,
    declarations: &ModuleDeclarations,
    data_id: DataId,
    description: &DataDescription,
    align_bytes: u64,
) -> DataObject {
    let declaration = declarations.get_data_decl(data_id);

    let contents = match &description.init {
        Init::Uninitialized => {
            panic!("data object `{}` was defined without contents", declaration.linkage_name(data_id))
        }
        Init::Zeros { size } => DataContents::Zeros { size_bytes: *size as u64 },
        Init::Bytes { contents } => DataContents::Bytes { bytes: contents.to_vec() },
    };

    let function_relocations =
        description.function_relocs.iter().map(|(offset, function)| DataRelocation {
            offset_bytes: *offset,
            symbol: index.reloc_target(&description.function_decls[*function]),
            addend: 0,
        });
    let data_relocations =
        description.data_relocs.iter().map(|(offset, global_value, addend)| DataRelocation {
            offset_bytes: *offset,
            symbol: index.reloc_target(&description.data_decls[*global_value]),
            addend: *addend,
        });
    let mut relocations: Vec<DataRelocation> = function_relocations.chain(data_relocations).collect();
    relocations.sort_by_key(|relocation| relocation.offset_bytes);

    // Cranelift 0.134 (Rust 1.99) keeps a Mach-O segment and flags beside the section name; neither means anything
    // for WASM.
    #[cfg(rp_rust_before_1_100)]
    let section = description.custom_segment_section.as_ref().map(|(_, section, _)| section.clone());
    #[cfg(not(rp_rust_before_1_100))]
    let section = description.custom_section.clone();

    DataObject {
        symbol: index.data(data_id),
        writable: declaration.writable,
        align_bytes,
        section,
        used: description.used,
        contents,
        relocations,
    }
}

#[cfg(test)]
mod tests {
    use cranelift_codegen::ir::{AbiParam, InstBuilder, Signature, types};
    use cranelift_codegen::isa::CallConv;
    use cranelift_codegen::settings;
    use cranelift_codegen::{Context, isa};
    use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift_module::Linkage as ModuleLinkage;
    use sabi_contracts::{Kind, WasmImport, frame, unframe};

    use super::*;

    fn module() -> RecordingModule {
        let flags = settings::Flags::new(settings::builder());
        RecordingModule::new(isa::lookup_by_name("pulley32").unwrap().finish(flags).unwrap())
    }

    /// One function that calls an imported function and reads two data objects, declared so
    /// that the function's private reference numbers and the symbol indices all differ.
    fn unit_with_data_references() -> UnitIr {
        let mut module = module();
        let mut signature = Signature::new(CallConv::SystemV);
        signature.returns.push(AbiParam::new(types::I32));

        let callee = module.declare_function("callee", ModuleLinkage::Import, &signature).unwrap();
        let reader = module.declare_function("reader", ModuleLinkage::Export, &signature).unwrap();
        let first = module.declare_data("first", ModuleLinkage::Local, false, false).unwrap();
        let second = module.declare_data("second", ModuleLinkage::Export, true, false).unwrap();

        let mut context = Context::new();
        context.func = ir::Function::with_name_signature(UserFuncName::user(0, 0), signature);
        let mut builder_context = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut context.func, &mut builder_context);
        let block = builder.create_block();
        builder.switch_to_block(block);
        let second_value = module.declare_data_in_func(second, builder.func);
        let callee_ref = module.declare_func_in_func(callee, builder.func);
        let first_value = module.declare_data_in_func(first, builder.func);
        let second_address = builder.ins().symbol_value(types::I32, second_value);
        let first_address = builder.ins().symbol_value(types::I32, first_value);
        let call = builder.ins().call(callee_ref, &[]);
        let called = builder.inst_results(call)[0];
        let sum = builder.ins().iadd(second_address, first_address);
        let sum = builder.ins().iadd(sum, called);
        builder.ins().return_(&[sum]);
        builder.seal_all_blocks();
        builder.finalize(module.target_config());
        module.define_function(reader, &mut context).unwrap();

        let mut description = DataDescription::new();
        description.define(vec![0; 8].into_boxed_slice());
        let first_in_data = module.declare_data_in_data(first, &mut description);
        let callee_in_data = module.declare_func_in_data(callee, &mut description);
        description.write_data_addr(4, first_in_data, 2);
        description.write_function_addr(0, callee_in_data);
        module.define_data(second, &description).unwrap();
        let mut description = DataDescription::new();
        description.define_zeroinit(16);
        module.define_data(first, &description).unwrap();

        build("unit", "wasm32-unknown-unknown", &module, &facts_importing("callee"))
    }

    /// Crate facts that give one symbol name a WASM import module.
    fn facts_importing(symbol: &str) -> CrateFacts {
        let import = WasmImport { module: "host".to_owned(), field: "call".to_owned() };
        let imports = BTreeMap::from([(symbol.to_owned(), import)]);
        CrateFacts { imports, debug: None, emit_settings: BTreeMap::new() }
    }

    fn text(function: &Function) -> &str {
        std::str::from_utf8(&function.body).unwrap()
    }

    /// The bug: a symbol global value printed as `userextname<n>` loses which symbol it names,
    /// and a reader binds it to the wrong one. Parse the text with Cranelift's own reader and
    /// check each global value against the symbol table.
    #[test]
    fn a_parsed_function_names_the_data_symbols_it_was_built_with() {
        let unit = unit_with_data_references();
        let text = text(&unit.functions[0]);
        assert!(!text.contains("userextname"), "{text}");

        let parsed = cranelift_reader::parse_functions(text).unwrap().remove(0);
        let named: Vec<&str> = parsed
            .global_values
            .values()
            .map(|global_value| {
                let ir::GlobalValueData::Symbol { name: ir::ExternalName::User(reference), .. } =
                    global_value
                else {
                    panic!("{global_value} is not a symbol")
                };
                let name = &parsed.params.user_named_funcs()[*reference];
                assert_eq!(name.namespace, SYMBOL_NAMESPACE);
                unit.symbols[name.index as usize].name.as_str()
            })
            .collect();
        assert_eq!(named, ["second", "first"]);

        let called = &parsed.dfg.ext_funcs.values().next().unwrap().name;
        let ir::ExternalName::User(reference) = called else { panic!("{called:?}") };
        let name = &parsed.params.user_named_funcs()[*reference];
        assert_eq!(unit.symbols[name.index as usize].name, "callee");
    }

    /// The bug: a relocation that points at the wrong symbol, or relocations out of offset
    /// order, which the contract's decoder refuses.
    #[test]
    fn data_relocations_name_symbols_and_ascend_by_offset() {
        let unit = unit_with_data_references();
        let second = unit.data.iter().find(|data| unit.symbols[data.symbol as usize].name == "second");
        let relocations: Vec<(u32, &str, i64)> = second
            .unwrap()
            .relocations
            .iter()
            .map(|relocation| {
                let symbol = unit.symbols[relocation.symbol as usize].name.as_str();
                (relocation.offset_bytes, symbol, relocation.addend)
            })
            .collect();
        assert_eq!(relocations, [(0, "callee", 0), (4, "first", 2)]);
    }

    /// The bug: a data object with no stated alignment written with any alignment but 1, which is what
    /// `cranelift-object` reads an absent one as (`teams/backend/COUPLING.md`): a wider one moves the objects
    /// after it, and a stated alignment that is dropped misaligns the object itself.
    #[test]
    fn a_data_object_with_no_stated_alignment_is_aligned_to_one_byte() {
        let mut module = module();
        for (name, align) in [("stated", Some(16)), ("unstated", None)] {
            let data = module.declare_data(name, ModuleLinkage::Export, false, false).unwrap();
            let mut description = DataDescription::new();
            description.define_zeroinit(4);
            description.align = align;
            module.define_data(data, &description).unwrap();
        }

        let facts = CrateFacts { imports: BTreeMap::new(), debug: None, emit_settings: BTreeMap::new() };
        let unit = build("unit", "wasm32-unknown-unknown", &module, &facts);
        let alignments: BTreeMap<&str, _> = unit
            .data
            .iter()
            .map(|data| (unit.symbols[data.symbol as usize].name.as_str(), data.align_bytes))
            .collect();
        assert_eq!(alignments, BTreeMap::from([("stated", 16), ("unstated", 1)]));
    }

    /// The bug: two equal constants written as two objects (rustc's tests compare their addresses, and the LLVM
    /// path keeps one), a writable or named object merged with an equal constant (two statics are two objects),
    /// a reference from code or data left on the symbol merged away, or the greater alignment of the two lost.
    /// The constant kept is the one defined first, here declared after the one written as it.
    #[test]
    fn equal_anonymous_constants_are_one_object_and_statics_stay_apart() {
        let mut module = module();
        let first = module.declare_anonymous_data(false, false).unwrap();
        let second = module.declare_anonymous_data(false, false).unwrap();
        let writable = module.declare_anonymous_data(true, false).unwrap();
        let named = module.declare_data("named", ModuleLinkage::Local, false, false).unwrap();
        let pointer_to_first = module.declare_anonymous_data(false, false).unwrap();
        let pointer_to_second = module.declare_anonymous_data(false, false).unwrap();
        for (data, align) in [(second, 8), (first, 1), (writable, 1), (named, 1)] {
            let mut description = DataDescription::new();
            description.define(vec![7; 4].into_boxed_slice());
            description.align = Some(align);
            module.define_data(data, &description).unwrap();
        }
        for (data, target) in [(pointer_to_first, first), (pointer_to_second, second)] {
            let mut description = DataDescription::new();
            description.define(vec![0; 4].into_boxed_slice());
            let target = module.declare_data_in_data(target, &mut description);
            description.write_data_addr(0, target, 0);
            module.define_data(data, &description).unwrap();
        }

        let mut signature = Signature::new(CallConv::SystemV);
        signature.returns.push(AbiParam::new(types::I32));
        let reader = module.declare_function("reader", ModuleLinkage::Export, &signature).unwrap();
        let mut context = Context::new();
        context.func = ir::Function::with_name_signature(UserFuncName::user(0, 0), signature);
        let mut builder_context = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut context.func, &mut builder_context);
        let block = builder.create_block();
        builder.switch_to_block(block);
        let first_value = module.declare_data_in_func(first, builder.func);
        let first_address = builder.ins().symbol_value(types::I32, first_value);
        builder.ins().return_(&[first_address]);
        builder.seal_all_blocks();
        builder.finalize(module.target_config());
        module.define_function(reader, &mut context).unwrap();

        let facts = CrateFacts { imports: BTreeMap::new(), debug: None, emit_settings: BTreeMap::new() };
        let unit = build("unit", "wasm32-unknown-unknown", &module, &facts);
        let objects: Vec<(&str, u64)> = unit
            .data
            .iter()
            .map(|data| (unit.symbols[data.symbol as usize].name.as_str(), data.align_bytes))
            .collect();
        assert_eq!(objects, [(".Ldata1", 8), (".Ldata2", 1), ("named", 1), (".Ldata4", 1)]);
        let kept = unit.symbols.iter().position(|symbol| symbol.name == ".Ldata1").unwrap();
        assert_eq!(unit.data[3].relocations[0].symbol as usize, kept);
        assert!(text(&unit.functions[0]).contains(&format!("symbol colocated u0:{kept}")), "{}", text(&unit.functions[0]));
    }

    /// The bug: an import module attached to a symbol that is not an import (the contract's reader refuses the
    /// unit), or left off the import it belongs to (the function is then imported from `env` under its symbol
    /// name, which no host provides).
    #[test]
    fn only_the_imported_function_names_its_import_module() {
        let mut module = module();
        let signature = Signature::new(CallConv::SystemV);
        module.declare_function("same_name", ModuleLinkage::Import, &signature).unwrap();
        module.declare_function("defined", ModuleLinkage::Export, &signature).unwrap();
        let facts = CrateFacts {
            imports: ["same_name", "defined"]
                .map(|name| (name.to_owned(), WasmImport { module: "host".to_owned(), field: name.to_owned() }))
                .into(),
            debug: None,
            emit_settings: BTreeMap::new(),
        };

        let unit = build("unit", "wasm32-unknown-unknown", &module, &facts);
        let imports: Vec<Option<&str>> = unit
            .symbols
            .iter()
            .map(|symbol| match &symbol.kind {
                SymbolKind::Function { import, .. } => import.as_ref().map(|import| import.module.as_str()),
                SymbolKind::Data { .. } => None,
            })
            .collect();
        assert_eq!(imports, [Some("host"), None]);
    }

    /// The bug: a crate compiled with an emit setting whose units do not carry it, so that emit runs every pass
    /// and a build that asked for one off is answered as if it had not.
    #[test]
    fn a_unit_carries_the_emit_settings_of_its_crate_beside_the_shared_ones() {
        let module = module();
        let emit_settings = BTreeMap::from([("emit.inline".to_owned(), "off".to_owned())]);
        let facts = CrateFacts { imports: BTreeMap::new(), debug: None, emit_settings };

        let unit = build("unit", "wasm32-unknown-unknown", &module, &facts);
        assert_eq!(unit.flags.get("emit.inline").map(String::as_str), Some("off"));
        assert!(unit.flags.contains_key("opt_level"));
    }

    /// The bug: a unit this crate builds that the contract's own reader refuses, which every program after this
    /// one would meet as a fault.
    #[test]
    fn the_contract_reads_back_the_unit_it_is_given() {
        let unit = unit_with_data_references();
        let framed = frame(&unit).unwrap();
        assert_eq!(&framed[..8], &UnitIr::TAG.bytes());
        assert_eq!(unframe::<UnitIr>(&framed).unwrap(), unit);
    }

    #[test]
    fn name_symbols_in_global_values_returns_original_buffer_when_unmodified() {
        let original = "function u0:0() system_v {\n    sig0 = () system_v\n\nblock0:\n    ; gv0 = symbol userextname0\n    return\n}\n".to_owned();
        let original_ptr = original.as_ptr();
        let result = name_symbols_in_global_values(original, &[42]);
        assert_eq!(result.as_ptr(), original_ptr, "no-rewrite path must not reallocate");
        assert!(result.contains("; gv0 = symbol userextname0"));
    }

    #[test]
    fn name_symbols_in_global_values_rewrites_preamble_and_preserves_body() {
        let input = concat!(
            "function u0:0() system_v {\n",
            "    gv0 = symbol colocated userextname1\n",
            "    gv1 = vmctx\n",
            "    gv2 = symbol userextname0+4\n",
            "\n",
            "block0:\n",
            "    ; gv3 = symbol userextname0\n",
            "    return\n",
            "}\n",
        )
        .to_owned();
        let expected = concat!(
            "function u0:0() system_v {\n",
            "    gv0 = symbol colocated u0:99\n",
            "    gv1 = vmctx\n",
            "    gv2 = symbol u0:7+4\n",
            "\n",
            "block0:\n",
            "    ; gv3 = symbol userextname0\n",
            "    return\n",
            "}\n",
        );
        assert_eq!(name_symbols_in_global_values(input, &[7, 99]), expected);
    }
}
