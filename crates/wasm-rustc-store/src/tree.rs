//! Putting a directory of source files into the store as a `SourceTree`.

use crate::{Store, StoreError};
use std::fs;
use std::io;
use std::path::Path;
use wasm_rustc_contracts::{Blob, Ref, SourceTree};

/// Stores every file under `directory` as a `Blob` and the whole as a `SourceTree`, keyed by path relative to
/// `directory`. Hidden files and directories (a leading `.`) are left out.
///
/// # Errors
///
/// [`StoreError::Io`] when a file cannot be read or a name is not UTF-8, and as [`Store::put`].
pub fn put_source_tree(store: &Store, directory: &Path) -> Result<Ref<SourceTree>, StoreError> {
    let mut tree = SourceTree::default();
    let mut waiting = vec![(directory.to_path_buf(), String::new())];
    while let Some((path, prefix)) = waiting.pop() {
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let name = entry.file_name().into_string().map_err(|_| not_utf8(&entry.path()))?;
            if name.starts_with('.') {
                continue;
            }

            let relative = format!("{prefix}{name}");
            if entry.file_type()?.is_dir() {
                waiting.push((entry.path(), format!("{relative}/")));
            } else {
                let blob = store.put_kind(&Blob(fs::read(entry.path())?))?;
                tree.files.insert(relative, blob);
            }
        }
    }
    store.put_kind(&tree)
}

fn not_utf8(path: &Path) -> StoreError {
    StoreError::Io(io::Error::new(io::ErrorKind::InvalidData, format!("{} is not a UTF-8 name", path.display())))
}
