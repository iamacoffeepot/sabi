//! Shows the compiler the libraries of the input's `LibrarySet`.
//!
//! rustc's crate locator reads the file system and looks for files named `lib<crate>*.rlib`; it has no socket that
//! could be pointed at a store. So each library is written into the run's scratch directory under the name the
//! locator looks for, as an archive with the one member rustc reads when it loads a crate, `lib.rmeta`, holding
//! the `CrateMetadata` artifact's bytes. No patch is needed: upstream's loader takes a `lib.rmeta` member that is
//! not an object file to be the metadata itself.
//!
//! The library's code is not in the file. Nothing in this program reads it: lowering stops at Cranelift IR, and
//! the objects go from the `LibrarySet` to the link program.
//!
//! A proc macro library is shown as the locator expects one, a dynamic library of the proc macro target, again
//! holding only metadata. Its code is a macro program, named in a second file beside the first; team macro's
//! relay, which fills the compiler's proc macro loading hole, is handed the first path and reads the second.

use std::fs;
use std::path::Path;

use wasm_rustc_contracts::{LibraryCode, LibrarySet};
use wasm_rustc_program::Run;

use crate::program::Fault;

/// The name of the metadata member in an rlib (`rustc_metadata::METADATA_FILENAME`), as an archive spells it.
const METADATA_MEMBER: &str = "lib.rmeta/";

/// The locator takes a proc macro crate only from a file named as a dynamic library of the proc macro target is
/// named, which for a WASM target is `<name>.wasm` (`rustc_metadata/src/locator.rs`, `find_commandline_library`).
const PROC_MACRO_SUFFIX: &str = ".wasm";

/// Appended to a proc macro library's file name: the file that holds the digest of its macro program
/// (`programs/macro/hosted/src/loader.rs`).
const PROGRAM_NAME_SUFFIX: &str = ".macro-program";

/// The libraries as the compiler was shown them.
pub struct Shown {
    /// The options that make the locator find them: one `--extern` per direct dependency, one search directory.
    pub arguments: Vec<String>,
    /// The file name each library of the set was written under, in the set's order. The compiler names a crate
    /// it links by its file, and this says which library of the set that is (`crate::linked_crates`).
    pub file_names: Vec<String>,
}

/// Writes every library of the set into `<scratch>/libraries`.
pub fn show(run: &Run, set: &LibrarySet, scratch: &Path) -> Result<Shown, Fault> {
    let mut shown = Shown { arguments: Vec::new(), file_names: Vec::new() };
    if set.libraries.is_empty() {
        return Ok(shown);
    }

    let directory = scratch.join("libraries");
    let scratch_fault = |error| Fault::Scratch(directory.clone(), error);
    fs::create_dir(&directory).map_err(scratch_fault)?;

    for library in &set.libraries {
        let metadata = run.read(library.metadata)?.0;
        // The digest keeps two versions of one crate apart, as the hash in a file name does for cargo.
        let digest = library.metadata.digest().to_string();
        let file_name = match &library.code {
            LibraryCode::Objects { .. } => format!("lib{}-{}.rlib", library.crate_name, &digest[..16]),
            LibraryCode::ProcMacro { .. } => format!("{}-{}{PROC_MACRO_SUFFIX}", library.crate_name, &digest[..16]),
        };
        let file = directory.join(&file_name);
        shown.file_names.push(file_name);

        match &library.code {
            LibraryCode::Objects { .. } => fs::write(&file, archive(&metadata)).map_err(scratch_fault)?,
            LibraryCode::ProcMacro { program } => {
                fs::write(&file, dynamic_library_section(&metadata)).map_err(scratch_fault)?;

                // Team macro's relay is given this path by the loader and reads the program's digest beside it.
                let mut named = file.clone().into_os_string();
                named.push(PROGRAM_NAME_SUFFIX);
                fs::write(named, program.digest().to_string()).map_err(scratch_fault)?;
            }
        }

        if let Some(extern_name) = &library.extern_name {
            shown.arguments.extend(["--extern".to_owned(), format!("{extern_name}={}", file.display())]);
        }
    }

    // Libraries that are only reached through another one are found by searching.
    shown.arguments.extend(["-L".to_owned(), directory.display().to_string()]);
    Ok(shown)
}

/// What the loader reads as a dynamic library's `.rustc` section: the metadata header, the length of the metadata
/// as 8 little-endian bytes, and the metadata (`rustc_metadata/src/locator.rs`, `get_metadata_section`). A file that
/// is not an object file is taken to be that section itself (`rustc_codegen_ssa/src/back/metadata.rs`,
/// `search_for_section`), so no module is written around it.
fn dynamic_library_section(metadata: &[u8]) -> Vec<u8> {
    let header_bytes = metadata.len().min(rustc_metadata::METADATA_HEADER.len());
    let mut out = metadata[..header_bytes].to_vec();
    out.extend_from_slice(&(metadata.len() as u64).to_le_bytes());
    out.extend_from_slice(metadata);
    out
}

/// An archive with one member, in the common `ar` format: a magic line, a 60-byte header of space-padded text
/// fields, the data, and a line break when the data's length is odd.
fn archive(metadata: &[u8]) -> Vec<u8> {
    let mut out = b"!<arch>\n".to_vec();
    let header = format!("{METADATA_MEMBER:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, 644, metadata.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(metadata);
    if metadata.len() % 2 == 1 {
        out.push(b'\n');
    }
    out
}
