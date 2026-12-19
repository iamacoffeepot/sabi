//! Defining the unit's data objects.

use super::EmitError;
use super::columns;
use super::custom_section::CustomSections;
use super::initialisers::{self, Initialisers};
use super::symbols::{Declared, Symbols};
use crate::unit_ir::{DataContents, DataObject, UnitIr};
use clif_to_wasm::object_module::WasmObjectModule;
use cranelift_module::{DataDescription, DataId, Module};
use std::collections::BTreeMap;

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

/// The lookup tables the unit's bodies read (`columns/`), each defined once: read-only data with no name, which
/// only the bodies that asked for the same bytes name.
#[derive(Default)]
pub(super) struct Tables {
    /// The data object of each table defined so far, by its bytes and alignment.
    defined: BTreeMap<(Vec<u8>, u8), DataId>,
}

impl Tables {
    /// The data object that holds the table's bytes, defined now unless a body before asked for the same.
    pub(super) fn define(&mut self, module: &mut WasmObjectModule, table: &columns::Table) -> Result<DataId, String> {
        let key = (table.bytes.clone(), table.align_bytes);
        if let Some(&id) = self.defined.get(&key) {
            return Ok(id);
        }
        let id = module.declare_anonymous_data(false, false).map_err(|error| error.to_string())?;
        let mut description = DataDescription::new();
        description.define(table.bytes.clone().into_boxed_slice());
        description.set_align(u64::from(table.align_bytes));
        module.define_data(id, &description).map_err(|error| error.to_string())?;
        self.defined.insert(key, id);
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use crate::unit_ir::{Function, FunctionEncoding, Linkage, Symbol, SymbolKind, UnitIr};

    /// A switch on a byte whose every arm, and its default, gives a number: a lookup in a table of 256 rows.
    fn classes(symbol: u32) -> Function {
        let body = format!(
            "function u0:{symbol}(i32) -> i32 system_v {{
            block0(v0: i32):
                v7 = load.i8 notrap v0
                v1 = uextend.i32 v7
                br_table v1, block4, [block1, block2, block1, block3]
            block1:
                v2 = iconst.i32 10
                jump block5(v2)
            block2:
                v3 = iconst.i32 11
                jump block5(v3)
            block3:
                v4 = iconst.i32 200
                jump block5(v4)
            block4:
                v5 = iconst.i32 12
                jump block5(v5)
            block5(v6: i32):
                return v6
            }}"
        );
        Function { symbol, location: None, encoding: FunctionEncoding::ClifText, body: body.into_bytes() }
    }

    /// Would catch a table a body reads that the object never defines, whose name the lowering could then not
    /// place, and the same bytes defined once for each body that reads them.
    #[test]
    fn a_lookup_table_two_bodies_read_is_data_of_the_object_once() {
        let exported = |name: &str| Symbol {
            name: name.to_owned(),
            linkage: Linkage::Export,
            kind: SymbolKind::Function { signature: "(i32) -> i32 system_v".to_owned(), import: None },
        };
        let unit = UnitIr {
            name: "classes".to_owned(),
            target: "wasm32-wasip1".to_owned(),
            cranelift_version: crate::CRANELIFT_VERSION.to_owned(),
            flags: vec![("opt_level".to_owned(), "speed_and_size".to_owned())],
            symbols: vec![exported("class_of"), exported("class_of_again")],
            functions: vec![classes(0), classes(1)],
            data: Vec::new(),
            source_files: Vec::new(),
            source_locations: Vec::new(),
            debug: None,
        };
        let object = crate::emit_object(&unit).expect("the unit is emitted");

        let mut table = vec![12; 256];
        table[..4].copy_from_slice(&[10, 11, 10, 200]);
        let found = object.windows(table.len()).filter(|window| *window == table.as_slice()).count();
        assert_eq!(found, 1);
    }
}
