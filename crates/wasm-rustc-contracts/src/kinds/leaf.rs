//! Leaf kinds: the payload is raw bytes to the end, with no count, so a store file less its tag is the file itself.

use crate::artifact::Kind;
use crate::plain::DecodeError;
use crate::reference::ErasedRef;
use alloc::string::String;
use alloc::vec::Vec;

macro_rules! raw_kind {
    ($(#[$meta:meta])* $kind:ident, $name:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Default)]
        pub struct $kind(pub Vec<u8>);

        impl Kind for $kind {
            const NAME: &'static str = $name;

            fn write_payload(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.0);
            }

            fn read_payload(payload: &[u8]) -> Result<Self, DecodeError> {
                Ok(Self(payload.to_vec()))
            }

            fn cite(&self, _out: &mut Vec<ErasedRef>) {}

            fn shape() -> String {
                String::from("raw")
            }
        }
    };
}

raw_kind!(
    /// Raw bytes: a source file's exact contents.
    Blob,
    "wasm_rustc.blob.v1"
);
raw_kind!(
    /// A crate's metadata exactly as rustc writes an `.rmeta` file.
    CrateMetadata,
    "wasm_rustc.crate_metadata.v1"
);
raw_kind!(
    /// What the analyse program worked out for some bodies of a crate, written so that another instance compiling
    /// the same crate reads the same values: the answer to a `CheckBodiesTask`. The layout is the program's own,
    /// and means something only to the program that wrote it.
    CheckedBodies,
    "wasm_rustc.analyse.checked_bodies.v1"
);
raw_kind!(
    /// One relocatable WebAssembly object file.
    Object,
    "wasm_rustc.object.v1"
);
raw_kind!(
    /// One finished WebAssembly module. A program is one too.
    Module,
    "wasm_rustc.module.v1"
);
