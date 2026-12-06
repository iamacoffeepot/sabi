//! Stands in for four `DepTrackingHash` implementations in `rustc_session/src/config.rs` when the
//! compiler is built as a program (`--cfg rp_fills`): the tracked option types that hold a path.
//!
//! Upstream hashes each with its `std::hash::Hash`, which reaches the standard library's
//! `impl Hash for Path`; that feeds the hasher a rotated `usize`, a different number on a 32-bit
//! host than on a 64-bit one (`fills/rustc_span/path_hash.rs` has the detail). The options hash is
//! mixed into the crate hash of every crate that writes metadata, so with `-Z remap-cwd-prefix`,
//! `-Z simulate-remapped-rust-src-base`, `-Z split-dwarf-out-dir`, `-C linker-plugin-lto=<path>`
//! or `-C profile-use=<file>` a `wasm32` compiler gave a crate another crate hash than native
//! rustc did.
//!
//! Each implementation here feeds the hasher what the derived `Hash` feeds it, in the same order
//! (an enum's discriminant, then the fields of the variant), with the one difference that a path
//! is walked by the fill of hole 0005, which hashes as a 64-bit Unix host on every host. The
//! matches are exhaustive on purpose: a new variant upstream stops the build here.

use std::hash::Hash;
use std::mem::discriminant;
use std::path::PathBuf;

use rustc_data_structures::stable_hash::StableHasher;
use rustc_span::rp_path_hash::hash_path_as_64_bit_host;

use super::dep_tracking::DepTrackingHash;
use super::{ErrorOutputType, LinkerPluginLto, OutFileName, SwitchWithOptPath};

impl DepTrackingHash for PathBuf {
    fn hash(&self, hasher: &mut StableHasher, _: ErrorOutputType, _for_crate_hash: bool) {
        hash_path_as_64_bit_host(self, hasher);
    }
}

impl DepTrackingHash for LinkerPluginLto {
    fn hash(&self, hasher: &mut StableHasher, _: ErrorOutputType, _for_crate_hash: bool) {
        Hash::hash(&discriminant(self), hasher);
        match self {
            LinkerPluginLto::LinkerPlugin(path) => hash_path_as_64_bit_host(path, hasher),
            LinkerPluginLto::LinkerPluginAuto | LinkerPluginLto::Disabled => {}
        }
    }
}

impl DepTrackingHash for SwitchWithOptPath {
    fn hash(&self, hasher: &mut StableHasher, _: ErrorOutputType, _for_crate_hash: bool) {
        Hash::hash(&discriminant(self), hasher);
        match self {
            SwitchWithOptPath::Enabled(path) => {
                // `Option`'s derived `Hash`: its discriminant, then the path if there is one.
                Hash::hash(&discriminant(path), hasher);
                if let Some(path) = path {
                    hash_path_as_64_bit_host(path, hasher);
                }
            }
            SwitchWithOptPath::Disabled => {}
        }
    }
}

impl DepTrackingHash for OutFileName {
    fn hash(&self, hasher: &mut StableHasher, _: ErrorOutputType, _for_crate_hash: bool) {
        Hash::hash(&discriminant(self), hasher);
        match self {
            OutFileName::Real(path) => hash_path_as_64_bit_host(path, hasher),
            OutFileName::Stdout => {}
        }
    }
}
