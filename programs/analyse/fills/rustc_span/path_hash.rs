//! Stands in for the derived `Hash` of `InnerRealFileName` in `rustc_span/src/lib.rs` when the
//! compiler is built as a program (`--cfg rp_fills`), so that a source file's identity does not
//! depend on the pointer width of the host the compiler runs on.
//!
//! The derived implementation hashes three `PathBuf`s with the standard library's
//! `impl Hash for Path`. That keeps a running `chunk_bits: usize`, rotates it right by two bits
//! after each path component and feeds it to the hasher last. A rotation of a `usize` gives a
//! different number on a 32-bit host than on a 64-bit one (after one three-byte component:
//! `0xC000_0000` against `0xC000_0000_0000_0000`), and the compiler's stable hasher, which widens
//! every `usize` to 64 bits so that hosts agree, cannot undo that. The hash becomes the
//! `StableSourceFileId` of every source file, which is written into crate metadata, and the crate
//! hash is a hash of the metadata's bytes: a `wasm32` compiler and an `x86_64` compiler gave
//! different metadata for the same crate.
//!
//! Here the same walk keeps `chunk_bits` as a `u64` on every host, so every host hashes a path as
//! a 64-bit Unix host does, and the program's metadata equals native rustc's.

use std::hash::{Hash, Hasher};
use std::path::Path;

use super::InnerRealFileName;

impl Hash for InnerRealFileName {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // The derived implementation's order: the fields as declared.
        hash_path_as_64_bit_host(&self.name, state);
        hash_path_as_64_bit_host(&self.working_directory, state);
        hash_path_as_64_bit_host(&self.embeddable_name, state);
    }
}

/// `impl Hash for Path` on a 64-bit Unix host: no prefix, `/` the only separator. Public for the
/// fill of hole 0007 in `rustc_session`, which hashes the options that hold a path the same way.
pub fn hash_path_as_64_bit_host<H: Hasher>(path: &Path, state: &mut H) {
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut component_start = 0;
    let mut chunk_bits: u64 = 0;

    for index in 0..bytes.len() {
        if bytes[index] != b'/' {
            continue;
        }
        if index > component_start {
            chunk_bits = hash_component(&bytes[component_start..index], chunk_bits, state);
        }
        // Skip the separator and a `.` component after it, which `components()` drops too.
        component_start = index + 1;
        component_start += match &bytes[component_start..] {
            [b'.'] | [b'.', b'/', ..] => 1,
            _ => 0,
        };
    }
    if component_start < bytes.len() {
        chunk_bits = hash_component(&bytes[component_start..], chunk_bits, state);
    }

    // The standard library calls `write_usize`; on a 64-bit host that is this number, and the
    // stable hasher writes a `usize` as 64 bits.
    state.write_u64(chunk_bits);
}

fn hash_component<H: Hasher>(component: &[u8], chunk_bits: u64, state: &mut H) -> u64 {
    state.write(component);
    chunk_bits.wrapping_add(component.len() as u64).rotate_right(2)
}
