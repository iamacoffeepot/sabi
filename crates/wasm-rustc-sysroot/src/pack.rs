//! Turns `.rlib` files into `Library` entries and a sorted `LibrarySet`.

use crate::archive;
use std::fs;
use std::io;
use std::path::Path;
use wasm_rustc_contracts::{Blob, CrateMetadata, Kind, Library, LibraryCode, LibrarySet, Object, Ref, SourceTree};
use wasm_rustc_store::Store;

/// The archive's own metadata member. It is a WebAssembly object wrapped around the metadata, and
/// when the crate was built with split metadata, as the distributed standard library is, around a
/// stub of it only (`rustc_codegen_ssa/src/back/link.rs`, `stub_or_full`). It is never carried:
/// the full metadata is the `.rmeta` file beside the `.rlib`.
const METADATA_MEMBER: &str = "lib.rmeta";
/// rustc's own list of which members are Rust objects (`rustc_codegen_ssa/src/back/rmeta_link.rs`).
/// A `Library` lists its objects itself, so this member is not carried.
const OBJECT_LIST_MEMBER: &str = "lib.rmeta-link";
/// How every `.rmeta` file begins (`rustc_metadata/src/rmeta/mod.rs`, `METADATA_HEADER`), without
/// the version byte that follows.
const METADATA_FILE_START: &[u8] = b"rust\0\0\0";

/// What a member of an `.rlib` is, by its name.
#[derive(Debug, PartialEq, Eq)]
enum Role {
    WrappedMetadata,
    ObjectList,
    Object,
    Unknown,
}

fn role(member_name: &str) -> Role {
    match member_name {
        METADATA_MEMBER => Role::WrappedMetadata,
        OBJECT_LIST_MEMBER => Role::ObjectList,
        name if Path::new(name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("o")) => Role::Object,
        _ => Role::Unknown,
    }
}

/// `libcore-6be462b58aeca308.rlib` and `libshapes.rlib` both name their crate after `lib`, and
/// cargo's hash follows the last `-`. A crate name itself never holds a `-`.
pub fn crate_name(rlib: &Path) -> Result<String, String> {
    let stem = rlib.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
    let named = stem
        .strip_prefix("lib")
        .ok_or_else(|| format!("{}: the file name does not begin with `lib`", rlib.display()))?;
    let name = named.rsplit_once('-').map_or(named, |(name, _hash)| name);
    Ok(name.to_owned())
}

/// The crate's metadata exactly as rustc writes an `.rmeta` file: the file of that name beside
/// the `.rlib`.
fn metadata_beside(rlib: &Path) -> Result<Vec<u8>, String> {
    let path = rlib.with_extension("rmeta");
    let metadata = fs::read(&path).map_err(|error| {
        format!("{}: {error}; an .rlib is packed only with its .rmeta file beside it", path.display())
    })?;
    if !metadata.starts_with(METADATA_FILE_START) {
        return Err(format!("{}: does not begin as an .rmeta file does", path.display()));
    }
    Ok(metadata)
}

/// Stores every file under `directory` and returns them as one `SourceTree`, each keyed by
/// `<prefix>/<path below directory>`. The prefix is the virtual path the library's metadata
/// records for that directory, without its leading `/` (`rustc/<commit>/library`), so a path in a
/// diagnostic finds its text. Hidden files are carried too: the tree is the directory as it is.
pub fn source_tree(store: &Store, directory: &Path, prefix: &str) -> Result<Ref<SourceTree>, String> {
    let mut tree = SourceTree::default();
    let mut waiting = vec![(directory.to_path_buf(), prefix.trim_matches('/').to_owned())];
    while let Some((path, key)) = waiting.pop() {
        let located = |error: io::Error| format!("{}: {error}", path.display());
        for entry in fs::read_dir(&path).map_err(located)? {
            let entry = entry.map_err(located)?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|name| format!("{}: not a UTF-8 name", name.to_string_lossy()))?;
            let key = format!("{key}/{name}");
            if entry.file_type().map_err(located)?.is_dir() {
                waiting.push((entry.path(), key));
                continue;
            }

            let text = fs::read(entry.path()).map_err(|error| format!("{}: {error}", entry.path().display()))?;
            tree.files.insert(key, stored(store, &Blob(text))?);
        }
    }
    stored(store, &tree)
}

/// Stores one library's metadata and objects, objects in archive order, and returns its entry.
/// `source` is the tree that holds the library's source text, when it came with any.
pub fn library(store: &Store, rlib: &Path, source: Option<Ref<SourceTree>>) -> Result<Library, String> {
    let located = |error: String| format!("{}: {error}", rlib.display());
    let archive = fs::read(rlib).map_err(|error| located(error.to_string()))?;

    let mut objects = Vec::new();
    for member in archive::members(&archive).map_err(located)? {
        match role(&member.name) {
            Role::WrappedMetadata | Role::ObjectList => {}
            Role::Object => objects.push(stored(store, &Object(member.bytes.to_vec()))?),
            Role::Unknown => {
                return Err(located(format!("member `{}` is neither metadata nor an object", member.name)));
            }
        }
    }

    Ok(Library {
        crate_name: crate_name(rlib)?,
        extern_name: None,
        metadata: stored(store, &CrateMetadata(metadata_beside(rlib)?))?,
        code: LibraryCode::Objects { objects },
        source,
    })
}

/// The set of the given libraries in the order the kind demands, whatever order they came in.
pub fn library_set(mut libraries: Vec<Library>) -> LibrarySet {
    libraries.sort_by_key(|library| (library.crate_name.clone().into_bytes(), library.metadata.digest()));
    LibrarySet { libraries }
}

fn stored<K: Kind>(store: &Store, value: &K) -> Result<Ref<K>, String> {
    store.put_kind(value).map_err(|error| format!("the store: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::archive_of;
    use std::env;
    use std::path::PathBuf;

    /// A store and a directory for library files, both beside the test binary in the build's
    /// output directory. The system temporary directory is on a disk the experiment must not fill.
    fn scratch(test: &str) -> (Store, PathBuf) {
        let test_binary = env::current_exe().expect("test setup");
        let root = test_binary.parent().expect("test setup").join(format!("scratch-{test}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("lib")).expect("test setup");
        (Store::at(root.join("store")), root.join("lib"))
    }

    fn rmeta_file(body: &str) -> Vec<u8> {
        [METADATA_FILE_START, body.as_bytes()].concat()
    }

    /// Writes `<name>.rlib` with the given members and, when given, `<name>.rmeta` beside it.
    fn write_library(directory: &Path, name: &str, members: &[(&str, &[u8])], rmeta: Option<&[u8]>) -> PathBuf {
        let rlib = directory.join(format!("{name}.rlib"));
        fs::write(&rlib, archive_of(members)).expect("test setup");
        if let Some(rmeta) = rmeta {
            fs::write(rlib.with_extension("rmeta"), rmeta).expect("test setup");
        }
        rlib
    }

    /// Catches: cutting at the first `-` or keeping the hash, either of which gives a crate name
    /// that no `extern crate` matches.
    #[test]
    fn the_crate_name_is_the_file_name_without_lib_and_hash() {
        let files =
            ["libcore-6be462b58aeca308.rlib", "librustc_std_workspace_core-c39432f55a6d3a6e.rlib", "libshapes.rlib"];

        let names = files.map(|file_name| crate_name(Path::new(file_name)).expect("test setup"));

        assert_eq!(names, ["core", "rustc_std_workspace_core", "shapes"]);
    }

    /// Catches: taking the archive's `lib.rmeta` member as the metadata. In the distributed
    /// standard library that member is a 156-byte object around a stub, and a compiler given it
    /// reports that the full metadata was not found.
    #[test]
    fn the_metadata_is_the_file_beside_the_archive_and_not_its_member() {
        let (store, directory) = scratch("metadata_beside");
        let full = rmeta_file("the full metadata");
        let members: [(&str, &[u8]); 2] = [("lib.rmeta", b"\0asm a wrapped stub"), ("unit.o", b"object")];
        let rlib = write_library(&directory, "libshapes-0123456789abcdef", &members, Some(&full));

        let library = library(&store, &rlib, None).expect("test setup");

        assert_eq!(store.get_kind(library.metadata).expect("test setup").0, full);
    }

    /// Catches: packing a library whose full metadata we cannot vouch for (no `.rmeta` file), or
    /// one whose `.rmeta` file is something else, such as the wrapped member copied out.
    #[test]
    fn a_library_without_a_real_rmeta_file_is_refused() {
        let (store, directory) = scratch("no_rmeta");
        let members: [(&str, &[u8]); 2] = [("lib.rmeta", b"\0asm wrapped"), ("unit.o", b"object")];
        let alone = write_library(&directory, "libalone", &members, None);
        let wrapped = write_library(&directory, "libwrapped", &members, Some(b"\0asm wrapped"));

        let refusals = [&alone, &wrapped].map(|rlib| library(&store, rlib, None).expect_err("expected error"));

        assert!(refusals[0].contains("libalone.rmeta"), "{}", refusals[0]);
        assert!(refusals[1].contains("does not begin as an .rmeta file"), "{}", refusals[1]);
    }

    /// Catches: storing objects sorted or deduplicated. The link program takes them in the order
    /// the units were produced, and two units may hold equal bytes.
    #[test]
    fn a_library_keeps_its_objects_in_archive_order_and_drops_the_object_list() {
        let (store, directory) = scratch("archive_order");
        let members: [(&str, &[u8]); 5] = [
            ("lib.rmeta", b"wrapped"),
            ("z.unit.o", b"equal bytes"),
            ("lib.rmeta-link", b"list"),
            ("a.unit.o", b"other bytes"),
            ("m.unit.o", b"equal bytes"),
        ];
        let rlib = write_library(&directory, "libshapes-0123456789abcdef", &members, Some(&rmeta_file("meta")));

        let library = library(&store, &rlib, None).expect("test setup");

        let LibraryCode::Objects { objects } = &library.code else {
            panic!("a Rust library has objects")
        };
        let contents: Vec<Vec<u8>> =
            objects.iter().map(|object| store.get_kind(*object).expect("test setup").0).collect();
        assert_eq!(contents, [&b"equal bytes"[..], b"other bytes", b"equal bytes"]);
        assert_eq!(library.crate_name, "shapes");
    }

    /// Catches: quietly packing a library with a member we do not understand (a native archive
    /// bundled into the rlib, bitcode), which would link to a module that is missing code.
    /// Catches a tree keyed by host path or with a leading `/`: the contract refuses such a key,
    /// and a key that is not the virtual path finds no text for a diagnostic.
    #[test]
    fn source_files_are_keyed_by_virtual_prefix_and_relative_path() {
        let (store, directory) = scratch("source-tree");
        let source = directory.join("library");
        fs::create_dir_all(source.join("core/src")).expect("test setup");
        fs::write(source.join("core/src/lib.rs"), b"pub mod num;").expect("test setup");
        fs::write(source.join("core/.hidden"), b"kept").expect("test setup");

        let tree = store
            .get_kind(source_tree(&store, &source, "/rustc/abc/library").expect("test setup"))
            .expect("test setup");

        let keys: Vec<&str> = tree.files.keys().map(String::as_str).collect();
        assert_eq!(keys, ["rustc/abc/library/core/.hidden", "rustc/abc/library/core/src/lib.rs"]);
        let text = store.get_kind(tree.files["rustc/abc/library/core/src/lib.rs"]).expect("test setup");
        assert_eq!(text.0, b"pub mod num;");
    }

    #[test]
    fn an_unknown_member_refuses_the_library() {
        let (store, directory) = scratch("unknown_member");
        let members: [(&str, &[u8]); 2] = [("lib.rmeta", b"wrapped"), ("native.a", b"archive")];
        let rlib = write_library(&directory, "libodd", &members, Some(&rmeta_file("meta")));

        let refused = library(&store, &rlib, None).expect_err("expected error");

        assert!(refused.contains("native.a"), "{refused}");
    }

    /// Catches: a set in directory-listing order, which differs between file systems and would
    /// give one sysroot two digests; the kind's own check refuses it at encode time.
    #[test]
    fn the_set_is_sorted_by_name_whatever_order_the_files_came_in() {
        let (store, directory) = scratch("set_order");
        let libraries: Vec<Library> = ["libstd", "liballoc", "libcore"]
            .iter()
            .map(|name| write_library(&directory, name, &[("lib.rmeta", b"wrapped")], Some(&rmeta_file(name))))
            .map(|rlib| library(&store, &rlib, None).expect("test setup"))
            .collect();

        let set = library_set(libraries);

        let names: Vec<&str> = set.libraries.iter().map(|library| library.crate_name.as_str()).collect();
        assert_eq!(names, ["alloc", "core", "std"]);
        store.put_kind(&set).expect("test setup");
    }
}
