//! The libraries a crate is compiled and linked against.

use super::{ascends, require};
use crate::artifact::plain_kind;
use crate::kinds::leaf::{CrateMetadata, Module, Object};
use crate::kinds::source::SourceTree;
use crate::plain::{plain_enum, plain_struct};
use crate::reference::Ref;
use alloc::string::String;
use alloc::vec::Vec;

plain_enum! {
    /// What a library brings beside its metadata.
    pub enum LibraryCode {
        /// A Rust library's objects, in the order its units were produced.
        Objects = 0 {
            /// The objects.
            objects: Vec<Ref<Object>>,
        },
        /// A proc macro crate's program.
        ProcMacro = 1 {
            /// The program.
            program: Ref<Module>,
        },
        /// No code: a Rust library checked with `--emit=metadata`, as native rustc's `.rmeta` file of it. A crate is
        /// checked against it; one that is linked with it is refused by rustc, as natively ("required to be available
        /// in rlib format"), because analyse shows it to rustc as an `.rmeta` file and not as an `.rlib`.
        Metadata = 2 {},
    }
}

plain_struct! {
    /// One dependency crate.
    pub struct Library {
        /// The crate's name as its metadata states it.
        pub crate_name: String,
        /// For a direct dependency, the text before `=` in `--extern`, modifiers included.
        pub extern_name: Option<String>,
        /// The crate's metadata.
        pub metadata: Ref<CrateMetadata>,
        /// Its objects or its program.
        pub code: LibraryCode,
        /// The library's source text by virtual path, for diagnostics that quote it: none when it came without.
        pub source: Option<Ref<SourceTree>>,
    }
}

plain_struct! {
    /// Every dependency crate, sorted by name and then by metadata digest.
    #[derive(Default)]
    pub struct LibrarySet {
        /// The libraries.
        pub libraries: Vec<Library>,
    }
}

plain_kind!(LibrarySet, "wasm_rustc.library_set.v2", |set| {
    let key = |library: &Library| (library.crate_name.clone().into_bytes(), library.metadata.digest());
    let sorted = ascends(&set.libraries, |first, second| key(first) < key(second));
    require(sorted, "libraries ascend by crate name, then metadata digest, none twice")
});
