//! Turning a decoded `UnitIr` into a relocatable ELF object for `x86_64` via `cranelift-object`.

use super::EmitError;
use super::function;
use super::symbols::{self, Declared, Symbols};
use crate::result::Refusal;
use crate::unit_ir::{DataContents, DataObject, UnitIr};
use cranelift_codegen::Context;
use cranelift_codegen::isa;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_module::{DataDescription, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};

/// Emits an `x86_64` `UnitIr` as one relocatable ELF object (with `.eh_frame` unwind tables).
pub(super) fn emit_object(unit: &UnitIr) -> Result<Vec<u8>, Vec<Refusal>> {
    let whole_unit = |error: EmitError| vec![refusal(None, &error)];

    let mut flags_builder = settings::builder();
    for (name, value) in &unit.flags {
        if matches!(name.as_str(), "tls_model" | "unwind_info") {
            continue;
        }
        let _ = flags_builder.set(name, value);
    }
    let _ = flags_builder.set("is_pic", "false");
    let _ = flags_builder.set("tls_model", "elf_gd");
    let _ = flags_builder.set("unwind_info", "true");
    let _ = flags_builder.set("enable_probestack", "false");
    let flags = settings::Flags::new(flags_builder);

    let isa_builder = isa::lookup_by_name("x86_64").map_err(|err| whole_unit(EmitError::Isa(err.to_string())))?;
    let isa = isa_builder.finish(flags).map_err(|err| whole_unit(EmitError::Isa(err.to_string())))?;

    let mut builder = ObjectBuilder::new(isa, unit.name.clone(), cranelift_module::default_libcall_names())
        .map_err(|err| whole_unit(EmitError::Isa(err.to_string())))?;
    builder.unwind_info(true);
    let mut module = ObjectModule::new(builder);

    let symbols = symbols::declare(&mut module, unit).map_err(whole_unit)?;

    let mut refusals = Vec::new();
    for object in &unit.data {
        if let Err(error) = define_data(&mut module, &symbols, object) {
            refusals.push(refusal(Some(object.symbol), &error));
        }
    }

    let mut ctx = Context::new();
    for func in &unit.functions {
        match function::prepare(unit, &symbols, func) {
            Ok(prepared) => {
                ctx.clear();
                ctx.func = prepared.body;
                if let Err(error) = module.define_function(prepared.id, &mut ctx) {
                    refusals.push(refusal(
                        Some(func.symbol),
                        &EmitError::Function { symbol: prepared.name, reason: error.to_string() },
                    ));
                }
            }
            Err(error) => refusals.push(refusal(Some(func.symbol), &error)),
        }
    }

    if !refusals.is_empty() {
        refusals.sort_by_key(|refusal| refusal.symbol);
        return Err(refusals);
    }

    let product = module.finish();
    product.emit().map_err(|err| whole_unit(EmitError::Isa(err.to_string())))
}

fn define_data(module: &mut ObjectModule, symbols: &Symbols<'_>, object: &DataObject) -> Result<(), EmitError> {
    let (name, declared) = symbols.defined(object.symbol, "a data object")?;
    let Declared::Data { id } = declared else {
        return Err(EmitError::WrongKind { symbol: name.to_owned(), wanted: "a data symbol" });
    };
    let failed = |reason: String| EmitError::Data { symbol: name.to_owned(), reason };

    let mut description = DataDescription::new();
    match &object.contents {
        DataContents::Zeros { size_bytes } => {
            let size_bytes =
                usize::try_from(*size_bytes).map_err(|_| failed(format!("{size_bytes} bytes do not fit")))?;
            if object.section.is_some() || !object.relocations.is_empty() {
                description.define(vec![0u8; size_bytes].into_boxed_slice());
            } else {
                description.define_zeroinit(size_bytes);
            }
        }
        DataContents::Bytes { bytes } => description.define(bytes.clone().into_boxed_slice()),
    }
    description.set_align(object.align_bytes);
    description.set_used(object.used);
    description.custom_section = object.section.clone();

    for relocation in &object.relocations {
        let (target_name, target) = symbols.get(relocation.symbol, || format!("a relocation in `{name}`"))?;
        match target {
            Declared::Function { id, .. } => {
                if relocation.addend != 0 {
                    return Err(failed(format!("relocation to function `{target_name}` has an addend")));
                }
                let function = module.declare_func_in_data(*id, &mut description);
                description.write_function_addr(relocation.offset_bytes, function);
            }
            Declared::Data { id } => {
                let data = module.declare_data_in_data(*id, &mut description);
                description.write_data_addr(relocation.offset_bytes, data, relocation.addend);
            }
        }
    }

    module.define_data(*id, &description).map_err(|error| failed(error.to_string()))
}

fn refusal(symbol: Option<u32>, error: &EmitError) -> Refusal {
    Refusal { symbol, location: None, message: error.to_string() }
}

#[cfg(test)]
mod tests {
    use crate::unit_ir::{
        DataContents, DataObject, DataRelocation, Function, FunctionEncoding, Linkage, Symbol, SymbolKind, UnitIr,
    };

    #[test]
    fn emits_x86_64_elf_object_with_eh_frame_and_custom_section() {
        let unit = UnitIr {
            name: "x86_unit".to_owned(),
            target: "x86_64-unknown-linux-musl".to_owned(),
            cranelift_version: crate::CRANELIFT_VERSION.to_owned(),
            flags: vec![("opt_level".to_owned(), "speed_and_size".to_owned())],
            symbols: vec![
                Symbol {
                    name: "add_one".to_owned(),
                    linkage: Linkage::Export,
                    kind: SymbolKind::Function { signature: "(i64) -> i64 system_v".to_owned(), import: None },
                },
                Symbol {
                    name: "INIT_FN".to_owned(),
                    linkage: Linkage::Local,
                    kind: SymbolKind::Data { thread_local: false },
                },
            ],
            functions: vec![Function {
                symbol: 0,
                location: None,
                encoding: FunctionEncoding::ClifText,
                body: b"function u0:0(i64) -> i64 system_v {\nblock0(v0: i64):\n    v1 = iconst.i64 1\n    v2 = iadd v0, v1\n    return v2\n}\n"
                    .to_vec(),
            }],
            data: vec![DataObject {
                symbol: 1,
                writable: false,
                align_bytes: 8,
                used: true,
                section: Some(".init_array".to_owned()),
                contents: DataContents::Zeros { size_bytes: 8 },
                relocations: vec![DataRelocation { offset_bytes: 0, symbol: 0, addend: 0 }],
            }],
            source_files: Vec::new(),
            source_locations: Vec::new(),
            debug: None,
        };

        let bytes = crate::emit_object(&unit).expect("x86_64 ELF emission must succeed");
        assert!(bytes.starts_with(b"\x7fELF"), "expected ELF magic");
        assert_eq!(bytes[4], 2, "expected ELFCLASS64");
        assert_eq!(bytes[5], 1, "expected ELFDATA2LSB");
        let e_machine = u16::from_le_bytes([bytes[18], bytes[19]]);
        assert_eq!(e_machine, 62, "expected EM_X86_64");
        assert!(bytes.windows(b".eh_frame".len()).any(|w| w == b".eh_frame"), "expected .eh_frame section");
        assert!(bytes.windows(b".init_array".len()).any(|w| w == b".init_array"), "expected .init_array section");
        assert!(bytes.windows(b"add_one".len()).any(|w| w == b"add_one"), "expected add_one symbol");
    }
}
