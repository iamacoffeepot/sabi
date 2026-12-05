//! Defining the unit's data objects.

use super::EmitError;
use super::custom_section::CustomSections;
use super::initialisers::{self, Initialisers};
use super::symbols::{Declared, Symbols};
use crate::unit_ir::{DataContents, DataObject, UnitIr};
use clif_to_wasm::object_module::WasmObjectModule;
use cranelift_module::{DataDescription, Module};

/// Where the data objects of a unit put what is not their bytes.
#[derive(Default)]
pub(super) struct Placed {
    /// The bytes of data that asks for a section, under that section's name.
    pub(super) custom_sections: CustomSections,
    /// The functions that data in an `.init_array` section names.
    pub(super) initialisers: Initialisers,
}

/// Defines one data object: its bytes, its alignment and the addresses the linker writes into it. Data that asks
/// for a section also has its bytes added to `placed.custom_sections`, under that name, except data in an
/// `.init_array` section, whose functions are listed in `placed.initialisers` instead.
pub(super) fn define(
    module: &mut WasmObjectModule,
    _unit: &UnitIr,
    symbols: &Symbols<'_>,
    object: &DataObject,
    placed: &mut Placed,
) -> Result<(), EmitError> {
    let (name, declared) = symbols.defined(object.symbol, "a data object")?;
    let Declared::Data { id } = declared else {
        return Err(EmitError::WrongKind { symbol: name.to_owned(), wanted: "a data symbol" });
    };
    let failed = |reason: String| EmitError::Data { symbol: name.to_owned(), reason };

    let mut description = DataDescription::new();
    match &object.contents {
        DataContents::Zeros { size_bytes } => {
            let size_bytes = usize::try_from(*size_bytes).map_err(|_| failed(format!("{size_bytes} bytes do not fit")))?;
            description.define_zeroinit(size_bytes);
        }
        DataContents::Bytes { bytes } => description.define(bytes.clone().into_boxed_slice()),
    }
    description.set_align(object.align_bytes);
    description.set_used(object.used);
    match &object.section {
        // An initialiser list is not bytes for a custom section: its functions go into the object's `linking`
        // section, and the data stays ordinary data. The section is never handed to the lowering, because the field
        // that would carry it has another name and type in each Cranelift line (0.134 `custom_segment_section`,
        // 0.135 `custom_section`), and this crate is built unchanged against whichever line the backend locks.
        Some(section) if section.starts_with(initialisers::PREFIX) => {
            placed.initialisers.list(section, object, symbols).map_err(failed)?;
        }
        Some(section) => {
            let holds_addresses = !object.relocations.is_empty();
            if holds_addresses {
                return Err(failed(format!("data in section `{section}` holds addresses, which a WASM custom section cannot")));
            }
            let zeros;
            let bytes = match &object.contents {
                DataContents::Bytes { bytes } => bytes.as_slice(),
                DataContents::Zeros { size_bytes } => {
                    let size_bytes = usize::try_from(*size_bytes).map_err(|_| failed(format!("{size_bytes} bytes do not fit")))?;
                    zeros = vec![0; size_bytes];
                    zeros.as_slice()
                }
            };
            placed.custom_sections.add(section, bytes);
        }
        None => {}
    }

    for relocation in &object.relocations {
        let (target_name, target) = symbols.get(relocation.symbol, || format!("a relocation in `{name}`"))?;
        match target {
            Declared::Function { id, .. } => {
                let has_addend = relocation.addend != 0;
                if has_addend {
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
