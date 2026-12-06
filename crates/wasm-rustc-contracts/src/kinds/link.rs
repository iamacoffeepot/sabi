//! The link program's root input and root result (draft).

use crate::artifact::plain_kind;
use crate::kinds::analyse::LinkDirectives;
use crate::kinds::leaf::{Blob, Module, Object};
use crate::kinds::library::{LibraryCode, LibrarySet};
use crate::kinds::options::Options;
use crate::kinds::source::Diagnostics;
use crate::plain::{plain_choice, plain_enum, plain_struct};
use crate::reference::Ref;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

plain_choice! {
    /// The shape of the finished module.
    pub enum LinkOutput {
        /// Exports and no entry point: what the engine loads.
        Component = 0,
        /// A `_start` entry point.
        Command = 1,
    }
}

plain_struct! {
    /// Objects that are not a Rust crate: a start object, a C library's members, a `#[link(kind = "static")]` library.
    pub struct NativeLibrary {
        /// The name as rustc names it: `crt1-command.o`, `c`.
        pub name: String,
        /// The objects, in the order an archive lists its members.
        pub objects: Vec<Ref<Object>>,
        /// True: every object is linked, as a start object or `+whole-archive`. False: objects are taken as needed.
        pub always: bool,
    }
}

plain_struct! {
    /// What a link reads of one library: its name and its objects.
    pub struct LinkLibrary {
        /// The crate's name as its metadata states it.
        pub crate_name: String,
        /// The library's objects, in the order its units were produced.
        pub objects: Vec<Ref<Object>>,
    }
}

plain_struct! {
    /// What a link reads of a library set: no metadata, no source text and no proc macro program, so that a link's
    /// input does not move when only those moved.
    #[derive(Default)]
    pub struct LinkLibraries {
        /// Exactly the Rust crates that are linked and have objects, in the order rustc hands them to the linker
        /// (`Compiled.linked_libraries`). The order decides: when two libraries define one symbol, the linker takes
        /// the first and never reads the other.
        pub libraries: Vec<LinkLibrary>,
    }
}

impl LinkLibraries {
    /// The part of `set` a link of one crate reads: the libraries `linked` names (`Compiled.linked_libraries` of the
    /// crate's analyse result against this set) that have objects, in that order. A proc macro library has none: its
    /// program runs during analyse and none of it is linked. An empty `linked` is a crate linked with no Rust crate,
    /// and the answer names no library.
    ///
    /// # Errors
    /// The first index of `linked` that names no library of `set` ([`Unlinkable::Missing`]), or a library with no code
    /// ([`Unlinkable::MetadataOnly`]): rustc refuses to link a crate that needs one, so an analyse result that names
    /// one is a mistake, never a library to skip.
    pub fn of(set: &LibrarySet, linked: &[u32]) -> Result<Self, Unlinkable> {
        let mut libraries = Vec::new();
        for &index in linked {
            let library = usize::try_from(index)
                .ok()
                .and_then(|position| set.libraries.get(position))
                .ok_or(Unlinkable::Missing(index))?;
            match &library.code {
                LibraryCode::Objects { objects } => {
                    libraries.push(LinkLibrary { crate_name: library.crate_name.clone(), objects: objects.clone() });
                }
                LibraryCode::ProcMacro { .. } => {}
                LibraryCode::Metadata {} => return Err(Unlinkable::MetadataOnly(index)),
            }
        }
        Ok(Self { libraries })
    }
}

/// Why a list of linked libraries names no link ([`LinkLibraries::of`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlinkable {
    /// The index names no library of the set.
    Missing(u32),
    /// The index names a library that has its metadata alone.
    MetadataOnly(u32),
}

impl fmt::Display for Unlinkable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(index) => write!(formatter, "library {index}, which the library set does not hold"),
            Self::MetadataOnly(index) => write!(formatter, "library {index}, which has its metadata and no code"),
        }
    }
}

plain_kind!(LinkLibraries, "wasm_rustc.link.libraries.v1");

plain_struct! {
    /// One module to link.
    pub struct LinkInput {
        /// The shape wanted.
        pub output: LinkOutput,
        /// The crate's own objects, in unit order, the allocator shim's among them when the crate type needs one.
        pub objects: Vec<Ref<Object>>,
        /// Libraries whose objects are linked in as needed.
        pub libraries: Ref<LinkLibraries>,
        /// What analyse told the linker.
        pub directives: LinkDirectives,
        /// The options analyse compiled the crate with.
        pub options: Ref<Options>,
        /// The toolchain's own objects that are not Rust crates (a start object, the C library), in link order. They
        /// are linked after the libraries.
        pub native: Vec<NativeLibrary>,
        /// The libraries `directives.native_libraries` names that the pipeline found, in the directives' order. They
        /// are linked after the crate's own objects and before the libraries.
        pub named_native: Vec<NativeLibrary>,
        /// The names of `directives.native_libraries` that the pipeline did not find, in the directives' order. A
        /// link with any fails, with one error.
        pub missing_native: Vec<String>,
    }
}

plain_kind!(LinkInput, "wasm_rustc.link.input.v1", |input| input.directives.check());

plain_enum! {
    /// How a link ended.
    pub enum LinkOutcome {
        /// An error stopped it. The diagnostics say which.
        Failed = 0 {},
        /// It linked.
        Linked = 1 {
            /// The finished module.
            module: Ref<Module>,
        },
    }
}

plain_struct! {
    /// The result of one link. A link error is a result too.
    pub struct LinkResult {
        /// Linker errors and warnings, in the same JSON form as the compiler's.
        pub diagnostics: Ref<Diagnostics>,
        /// How it ended.
        pub outcome: LinkOutcome,
        /// Every byte native rustc writes to standard output while it links: the answers to `--print link-args` and
        /// `--print native-static-libs`. Always present; the empty blob when nothing was written.
        pub standard_output: Ref<Blob>,
    }
}

plain_kind!(LinkResult, "wasm_rustc.link.result.v1");
