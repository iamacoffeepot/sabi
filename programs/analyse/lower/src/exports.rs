//! The symbols a linked crate's module exports.

use rustc_codegen_ssa::SymbolExport;
use rustc_structures::CrateType;

/// The names the module must export, ascending and none twice, from what rustc works out for each of the crate's types.
///
/// A crate can be a library as well as what is linked (`cdylib` and `rlib`). rustc works the symbols of the library
/// out too, and those are more: what crates that use it may call, the allocator's functions among them. Upstream
/// links each type by itself with its own list and never links an `rlib`, so that list is left out.
pub fn of_linked_types<'a>(by_type: impl IntoIterator<Item = (CrateType, &'a [SymbolExport])>) -> Vec<String> {
    let linked = by_type.into_iter().filter(|(crate_type, _)| *crate_type != CrateType::Rlib);
    let mut names: Vec<String> =
        linked.flat_map(|(_, symbols)| symbols).map(|symbol| symbol.name.clone()).collect();
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use rustc_middle::middle::exported_symbols::SymbolExportKind;

    use super::*;

    fn exports(names: &[&str]) -> Vec<SymbolExport> {
        names.iter().map(|name| SymbolExport::new((*name).to_owned(), SymbolExportKind::Text)).collect()
    }

    /// Catches a module that is a library too exporting what only the library does: the allocator's functions then
    /// stay in the module, and are entries of it that the same crate built by native rustc does not have.
    #[test]
    fn a_module_does_not_export_what_only_its_library_does() {
        let module = exports(&["run", "init"]);
        let library = exports(&["run", "init", "__rust_alloc", "__rust_dealloc"]);
        let by_type = [(CrateType::Cdylib, module.as_slice()), (CrateType::Rlib, library.as_slice())];
        assert_eq!(of_linked_types(by_type), ["init", "run"]);
    }
}
