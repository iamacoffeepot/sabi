//! A `cranelift_module::Module` that records what it is given.

use std::collections::BTreeMap;
use std::sync::Arc;

use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::isa::TargetIsa;
use cranelift_codegen::{CodegenError, Context, ir};
use cranelift_module::{
    DataDescription, DataId, FuncId, Linkage, Module, ModuleDeclarations, ModuleError, ModuleReloc,
    ModuleResult,
};

use crate::aliases::StaticAlias;
use crate::locations::LocationTable;

/// Everything one codegen unit declares and defines, held as Cranelift's own data.
///
/// The upstream backend drives this through the `Module` trait exactly as it drives an object
/// file writer. Where an object writer would compile a function, this keeps the function's IR.
pub struct RecordingModule {
    isa: Arc<dyn TargetIsa>,
    declarations: ModuleDeclarations,
    /// Defined functions in definition order.
    functions: Vec<(FuncId, ir::Function)>,
    /// Defined data objects in definition order.
    data_objects: Vec<(DataId, DataDescription)>,
    /// The source locations the functions' marks index. Empty when the crate is built without debug information.
    locations: LocationTable,
    /// The crate's statics that are declared under a foreign item's symbol in place of their own, by their own
    /// symbol (`aliases::static_aliases`). Empty for the allocator shim and in tests that do not set it.
    static_aliases: BTreeMap<String, StaticAlias>,
}

impl RecordingModule {
    pub fn new(isa: Arc<dyn TargetIsa>) -> RecordingModule {
        RecordingModule {
            isa,
            declarations: ModuleDeclarations::default(),
            functions: Vec::new(),
            data_objects: Vec::new(),
            locations: LocationTable::default(),
            static_aliases: BTreeMap::new(),
        }
    }

    pub fn set_static_aliases(&mut self, static_aliases: BTreeMap<String, StaticAlias>) {
        self.static_aliases = static_aliases;
    }

    pub fn locations(&self) -> &LocationTable {
        &self.locations
    }

    pub fn set_locations(&mut self, locations: LocationTable) {
        self.locations = locations;
    }

    pub fn functions(&self) -> &[(FuncId, ir::Function)] {
        &self.functions
    }

    pub fn data_objects(&self) -> &[(DataId, DataDescription)] {
        &self.data_objects
    }

    fn function_is_defined(&self, func_id: FuncId) -> bool {
        self.functions.iter().any(|(defined, _)| *defined == func_id)
    }

    fn data_is_defined(&self, data_id: DataId) -> bool {
        self.data_objects.iter().any(|(defined, _)| *defined == data_id)
    }
}

impl Module for RecordingModule {
    fn isa(&self) -> &dyn TargetIsa {
        &*self.isa
    }

    fn declarations(&self) -> &ModuleDeclarations {
        &self.declarations
    }

    fn declare_function(
        &mut self,
        name: &str,
        linkage: Linkage,
        signature: &ir::Signature,
    ) -> ModuleResult<FuncId> {
        let (func_id, _) = self.declarations.declare_function(name, linkage, signature)?;
        Ok(func_id)
    }

    fn declare_anonymous_function(&mut self, signature: &ir::Signature) -> ModuleResult<FuncId> {
        self.declarations.declare_anonymous_function(signature)
    }

    fn declare_data(
        &mut self,
        name: &str,
        linkage: Linkage,
        writable: bool,
        tls: bool,
    ) -> ModuleResult<DataId> {
        // A static that satisfies a foreign item is declared under that item's symbol: a reference stays an
        // import, and the definition takes the alias's linkage.
        let (name, linkage) = match self.static_aliases.get(name) {
            Some(alias) if linkage == Linkage::Import => (alias.symbol.as_str(), Linkage::Import),
            Some(alias) => (alias.symbol.as_str(), alias.linkage),
            None => (name, linkage),
        };
        let (data_id, _) = self.declarations.declare_data(name, linkage, writable, tls)?;
        Ok(data_id)
    }

    fn declare_anonymous_data(&mut self, writable: bool, tls: bool) -> ModuleResult<DataId> {
        self.declarations.declare_anonymous_data(writable, tls)
    }

    /// Keeps the function's IR. Nothing is compiled, so the control plane is never consulted.
    fn define_function_with_control_plane(
        &mut self,
        func_id: FuncId,
        ctx: &mut Context,
        _ctrl_plane: &mut ControlPlane,
    ) -> ModuleResult<()> {
        let declaration = self.declarations.get_function_decl(func_id);
        if !declaration.linkage.is_definable() {
            let name = declaration.linkage_name(func_id).into_owned();
            return Err(ModuleError::InvalidImportDefinition(name));
        }
        if self.function_is_defined(func_id) {
            let name = declaration.linkage_name(func_id).into_owned();
            return Err(ModuleError::DuplicateDefinition(name));
        }

        self.functions.push((func_id, ctx.func.clone()));
        Ok(())
    }

    /// Machine code has no place in a unit of IR.
    fn define_function_bytes(
        &mut self,
        func_id: FuncId,
        _alignment: u64,
        _bytes: &[u8],
        _relocs: &[ModuleReloc],
    ) -> ModuleResult<()> {
        let name = self.declarations.get_function_decl(func_id).linkage_name(func_id).into_owned();
        Err(ModuleError::Compilation(CodegenError::Unsupported(format!(
            "`{name}` was defined as machine code; this module records Cranelift IR only"
        ))))
    }

    fn define_data(&mut self, data_id: DataId, data: &DataDescription) -> ModuleResult<()> {
        let declaration = self.declarations.get_data_decl(data_id);
        if !declaration.linkage.is_definable() {
            let name = declaration.linkage_name(data_id).into_owned();
            return Err(ModuleError::InvalidImportDefinition(name));
        }
        if self.data_is_defined(data_id) {
            let name = declaration.linkage_name(data_id).into_owned();
            return Err(ModuleError::DuplicateDefinition(name));
        }

        self.data_objects.push((data_id, data.clone()));
        Ok(())
    }
}
