//! Linux 2 MiB transparent hugepage collapse for large precompiled Wasmtime `.cwasm` modules.
//!
//! Large compiled guest modules (such as `analyse.cwasm`, 150-250 MiB of executable `.text`) suffer
//! significant iTLB miss overhead on 4 KiB pages. When `CONFIG_READ_ONLY_THP_FOR_FS` is disabled in
//! the host kernel, file-backed `Module::deserialize_file` mappings cannot be collapsed into 2 MiB
//! hugepages. Deserializing large cached modules into anonymous memory (`Module::deserialize`) and
//! issuing `MADV_COLLAPSE` on the brand-new executable mapping promotes `.text` to 2 MiB hugepages
//! before any thread executes it.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use wasmtime::{Engine, Module};

const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const PROT_EXEC: i32 = 4;

/// Linux `MADV_COLLAPSE` (kernel 6.1+, identical on x86-64 and aarch64).
const MADV_COLLAPSE: i32 = 25;

/// 2 MiB hugepage granularity on x86-64 and aarch64 Linux.
const HUGE_PAGE_BYTES: usize = 2 << 20;

/// Smallest `.cwasm` file size (4 MiB) worth copying into anonymous memory for hugepage collapse.
const MIN_MODULE_BYTES: u64 = 4 << 20;

/// Serializes anonymous deserialization and `/proc/self/maps` diffing so only brand-new mappings
/// owned by the in-progress `Module` are ever touched.
static DESERIALIZE_LOCK: Mutex<()> = Mutex::new(());

unsafe extern "C" {
    fn mprotect(address: *mut u8, length_bytes: usize, protection: i32) -> i32;
    fn madvise(address: *mut u8, length_bytes: usize, advice: i32) -> i32;
}

/// Deserializes a precompiled `.cwasm` at `path`, promoting large `.text` mappings to 2 MiB
/// hugepages on a best-effort basis.
///
/// # Safety
///
/// Same as [`Module::deserialize_file`] and [`Module::deserialize`]: `path` must hold bytes
/// produced by [`Engine::precompile_module`] for a compatible Wasmtime release.
pub unsafe fn deserialize_module(engine: &Engine, path: &Path) -> wasmtime::Result<Module> {
    let file_bytes = fs::metadata(path).map_or(0, |metadata| metadata.len());
    if file_bytes < MIN_MODULE_BYTES {
        // SAFETY: Caller guarantees `path` holds a trusted precompiled module.
        return unsafe { Module::deserialize_file(engine, path) };
    }

    let Ok(bytes) = fs::read(path) else {
        // SAFETY: Caller guarantees `path` holds a trusted precompiled module.
        return unsafe { Module::deserialize_file(engine, path) };
    };

    let guard = DESERIALIZE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let before = read_anonymous_exec_mappings();

    // SAFETY: Caller guarantees `bytes` came from a trusted precompiled `.cwasm` file.
    let module = unsafe { Module::deserialize(engine, &bytes) }?;

    let after = read_anonymous_exec_mappings();
    for &(start_bytes, end_bytes) in after.difference(&before) {
        if !try_collapse_mapping(start_bytes, end_bytes) {
            // If restoring executable permission failed, discard the anonymous module and fall
            // back to file-backed deserialization.
            drop(module);
            drop(guard);
            // SAFETY: Caller guarantees `path` holds a trusted precompiled module.
            return unsafe { Module::deserialize_file(engine, path) };
        }
    }

    drop(guard);
    Ok(module)
}

/// Parses `/proc/self/maps` and returns `(start_bytes, end_bytes)` for every anonymous `r-xp`
/// mapping of at least one 2 MiB hugepage.
fn read_anonymous_exec_mappings() -> BTreeSet<(usize, usize)> {
    let Ok(contents) = fs::read_to_string("/proc/self/maps") else {
        return BTreeSet::new();
    };
    parse_anonymous_exec_mappings(&contents)
}

fn parse_anonymous_exec_mappings(contents: &str) -> BTreeSet<(usize, usize)> {
    let mut mappings = BTreeSet::new();
    for line in contents.lines() {
        let mut fields = line.split_whitespace();
        let Some(range) = fields.next() else {
            continue;
        };
        let Some(permissions) = fields.next() else {
            continue;
        };
        if permissions != "r-xp" {
            continue;
        }
        // Skip offset, device, inode; anonymous mappings have no trailing pathname field.
        let _offset = fields.next();
        let _device = fields.next();
        let _inode = fields.next();
        if fields.next().is_some() {
            continue;
        }
        let Some((start_hex, end_hex)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start_bytes), Ok(end_bytes)) =
            (usize::from_str_radix(start_hex, 16), usize::from_str_radix(end_hex, 16))
        else {
            continue;
        };
        if end_bytes.saturating_sub(start_bytes) >= HUGE_PAGE_BYTES {
            mappings.insert((start_bytes, end_bytes));
        }
    }
    mappings
}

/// Computes the 2 MiB-aligned interior `(start_bytes, length_bytes)` of `[start_bytes, end_bytes)`.
fn aligned_hugepage_interior(start_bytes: usize, end_bytes: usize) -> Option<(usize, usize)> {
    let mask = HUGE_PAGE_BYTES - 1;
    let aligned_start_bytes = start_bytes.checked_add(mask)? & !mask;
    let aligned_end_bytes = end_bytes & !mask;
    let length_bytes = aligned_end_bytes.checked_sub(aligned_start_bytes)?;
    if length_bytes == 0 {
        None
    } else {
        Some((aligned_start_bytes, length_bytes))
    }
}

/// Temporarily switches the newly created, unshared VMA `[start_bytes, end_bytes)` to `RW`, issues
/// best-effort `MADV_COLLAPSE` on its 2 MiB-aligned interior, and restores `RX`.
///
/// Returns `false` only if restoring `PROT_READ | PROT_EXEC` fails.
fn try_collapse_mapping(start_bytes: usize, end_bytes: usize) -> bool {
    let Some((aligned_start_bytes, aligned_length_bytes)) = aligned_hugepage_interior(start_bytes, end_bytes) else {
        return true;
    };
    let full_length_bytes = end_bytes - start_bytes;
    let full_pointer = start_bytes as *mut u8;
    let aligned_pointer = aligned_start_bytes as *mut u8;

    // SAFETY: `[start_bytes, end_bytes)` is a brand-new anonymous `r-xp` VMA just created by
    // `Module::deserialize` while `DESERIALIZE_LOCK` is held and before `Module` is returned to
    // any caller, so no thread is executing or accessing it. Protecting the whole VMA avoids VMA
    // splits.
    let made_writable = unsafe { mprotect(full_pointer, full_length_bytes, PROT_READ | PROT_WRITE) };
    if made_writable != 0 {
        return true;
    }

    // SAFETY: `[aligned_start_bytes, aligned_start_bytes + aligned_length_bytes)` lies inside the
    // writable anonymous VMA above and is 2 MiB-aligned. Best-effort: ignore kernel refusal.
    let _ = unsafe { madvise(aligned_pointer, aligned_length_bytes, MADV_COLLAPSE) };

    // SAFETY: Restores the exact original `PROT_READ | PROT_EXEC` protection of the whole VMA.
    unsafe { mprotect(full_pointer, full_length_bytes, PROT_READ | PROT_EXEC) == 0 }
}

#[cfg(test)]
mod tests {
    use super::{HUGE_PAGE_BYTES, aligned_hugepage_interior, parse_anonymous_exec_mappings};

    #[test]
    fn parse_maps_extracts_only_large_anonymous_executable_regions() {
        let sample = "\
7f0000000000-7f0000100000 r-xp 00000000 00:00 0\n\
7f0001000000-7f0002800000 r-xp 00000000 00:00 0                          \n\
7f0003000000-7f0005000000 rw-p 00000000 00:00 0\n\
7f0006000000-7f0008000000 r-xp 00000000 fd:01 12345                      /tmp/test.cwasm\n\
7f0009000000-7f000b000000 r-xp 00000000 00:00 0                          [vdso]\n";

        let found = parse_anonymous_exec_mappings(sample);
        assert_eq!(found.len(), 1);
        assert!(found.contains(&(0x7f00_0100_0000, 0x7f00_0280_0000)));
    }

    #[test]
    fn collapse_range_aligns_interior_to_two_mebibytes() {
        // Exact 2 MiB alignment: full range.
        assert_eq!(
            aligned_hugepage_interior(4 * HUGE_PAGE_BYTES, 7 * HUGE_PAGE_BYTES),
            Some((4 * HUGE_PAGE_BYTES, 3 * HUGE_PAGE_BYTES))
        );
        // Unaligned ends: rounds start up, end down.
        assert_eq!(
            aligned_hugepage_interior(4 * HUGE_PAGE_BYTES + 4_096, 7 * HUGE_PAGE_BYTES - 4_096),
            Some((5 * HUGE_PAGE_BYTES, HUGE_PAGE_BYTES))
        );
        // Spans less than one aligned 2 MiB page: nothing to collapse.
        assert_eq!(aligned_hugepage_interior(4 * HUGE_PAGE_BYTES + 4_096, 6 * HUGE_PAGE_BYTES - 4_096), None);
    }
}
