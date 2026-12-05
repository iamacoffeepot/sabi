//! What a caller hands in and reads back: the source tree and the diagnostics.

use super::require;
use crate::artifact::plain_kind;
use crate::kinds::leaf::Blob;
use crate::plain::plain_struct;
use crate::reference::Ref;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

plain_struct! {
    /// A crate's source files by path.
    #[derive(Default)]
    pub struct SourceTree {
        /// Path to file contents.
        pub files: BTreeMap<String, Ref<Blob>>,
    }
}

plain_kind!(SourceTree, "wasm_rustc.source_tree.v1", |tree| {
    require(
        tree.files.keys().all(|path| is_tree_path(path)),
        "a source tree path is relative, with no empty, `.` or `..` segment",
    )
});

/// Whether `path` is one a source tree or an output directory may hold: relative, `/`-separated, with no empty, `.`
/// or `..` segment.
pub fn is_tree_path(path: &str) -> bool {
    let plain_segment = |segment: &str| !segment.is_empty() && segment != "." && segment != "..";
    !path.contains('\\') && path.split('/').all(plain_segment)
}

plain_struct! {
    /// Diagnostics in emission order, each one JSON object as native rustc writes a line under `--error-format=json`.
    #[derive(Default)]
    pub struct Diagnostics {
        /// One JSON object each, without a line break.
        pub items: Vec<String>,
    }
}

plain_kind!(Diagnostics, "wasm_rustc.diagnostics.v1");
