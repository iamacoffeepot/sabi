//! Giving a kept state to a fresh instance: its pages mapped private and copy-on-write from the snapshot file where
//! the platform can, read into the memory where it cannot.

use super::file::{Kept, Snapshot};
use super::{Made, PAGE_BYTES, WASM_PAGE_BYTES, memory};
use crate::Fault;
use crate::engine::{Limits, State};
#[cfg(target_os = "linux")]
use crate::memory_file;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use wasmtime::{Engine, Instance, Memory, Store, Val};

/// How kept pages reach an instance's memory.
#[derive(Clone, Copy, Debug)]
pub enum Restore {
    /// Each run of pages aligned to the host's pages is mapped from the file, private and copy-on-write, so a run
    /// costs a page fault for each page it touches; a run that is not aligned is read in.
    ///
    /// Only for an engine that unmaps a memory when its instance is dropped, as the runner's on-demand allocator
    /// does: see [`Restore::for_engine`].
    Map { host_page_bytes: usize },
    /// Every run is read into the memory: a platform without `mmap`, or a pooling engine.
    Read,
}

impl Restore {
    /// The way to restore into a memory of `engine`. A pooling engine reads the image in, and never maps it: its
    /// allocator keeps a memory's slot for the next instance and gives back the slot's pages with `madvise`, and
    /// under a private file mapping that brings back the file's pages, so the next instance in the slot could start
    /// with the image where it expects its own memory. Any other engine unmaps a memory when its instance is dropped,
    /// and restores as the host can.
    pub fn for_engine(engine: &Engine) -> Self {
        if pools(engine) {
            Self::Read
        } else {
            Self::of_host()
        }
    }

    /// The way this platform restores.
    #[cfg(unix)]
    pub fn of_host() -> Self {
        unsafe extern "C" {
            fn getpagesize() -> i32;
        }
        // SAFETY: `getpagesize` takes nothing and only answers the host's page size.
        let host_page_bytes = unsafe { getpagesize() };
        match usize::try_from(host_page_bytes) {
            Ok(host_page_bytes) if host_page_bytes > 0 => Self::Map { host_page_bytes },
            _ => Self::Read,
        }
    }

    /// The way this platform restores.
    #[cfg(not(unix))]
    pub const fn of_host() -> Self {
        Self::Read
    }

    /// Whether the run of `length` bytes from `address` in the memory, kept at `offset` in the file, is mapped.
    pub(super) fn maps(self, address: usize, length: usize, offset: u64) -> bool {
        let Self::Map { host_page_bytes } = self else {
            return false;
        };
        let page = host_page_bytes as u64;
        let address_aligned = address.is_multiple_of(host_page_bytes);
        let length_aligned = length.is_multiple_of(host_page_bytes);
        let offset_aligned = offset.is_multiple_of(page);
        address_aligned && length_aligned && offset_aligned
    }
}

impl Snapshot {
    /// Gives a fresh instance the kept state: its memory grown to the kept size and the kept pages placed as
    /// `restore` says, its globals set, and its fuel lowered by what the first step burned.
    pub fn give(
        &self,
        store: &mut Store<State>,
        instance: &Instance,
        limits: Limits,
        restore: Restore,
    ) -> Result<(), Fault> {
        let memory = sized(store, instance, limits, self.fuel_burned, self.memory_bytes)?;
        let mut file = fs::File::open(&self.path).map_err(Fault::runner)?;
        let mut offset = self.data_offset;
        for (first, count) in &self.runs {
            let start = *first as usize * PAGE_BYTES;
            let length = *count as usize * PAGE_BYTES;
            let bytes = memory
                .data_mut(&mut *store)
                .get_mut(start..start + length)
                .ok_or_else(|| Fault::runner("a kept page outside the memory"))?;
            let address = bytes.as_mut_ptr();
            if restore.maps(address as usize, length, offset) {
                // SAFETY: the range is inside the memory's accessible bytes (taken from its slice above), whose
                // pages the engine maps readable and writable, and aligned to the host's pages (checked by
                // `maps`); it is replaced by a private mapping of the same protection, so the engine's view of the
                // memory is unchanged and a write copies the page, never touching the file. The slice is not used
                // again.
                unsafe { map_private(&file, address, length, offset) }.map_err(Fault::runner)?;
            } else {
                file.seek(SeekFrom::Start(offset)).map_err(Fault::runner)?;
                file.read_exact(bytes).map_err(Fault::runner)?;
            }
            offset += length as u64;
        }
        set_globals(store, instance, &self.globals)
    }
}

impl Made {
    /// Gives a fresh instance this state as [`Snapshot::give`] gives a kept one, with each kept page copied into
    /// the memory: for a state that is given once and never written to a file.
    pub fn give(&self, store: &mut Store<State>, instance: &Instance, limits: Limits) -> Result<(), Fault> {
        let memory = sized(store, instance, limits, self.fuel_burned, self.memory_bytes)?;
        let bytes = memory.data_mut(&mut *store);
        for (index, page) in &self.pages {
            let start = *index as usize * PAGE_BYTES;
            bytes
                .get_mut(start..start + page.len())
                .ok_or_else(|| Fault::runner("a kept page outside the memory"))?
                .copy_from_slice(page);
        }
        set_globals(store, instance, &self.globals)
    }
}

/// The memory of a fresh instance, grown to the `memory_bytes` a kept state had, with the instance's fuel lowered
/// by what the kept state had burned.
pub(super) fn sized(
    store: &mut Store<State>,
    instance: &Instance,
    limits: Limits,
    fuel_burned: u64,
    memory_bytes: u64,
) -> Result<Memory, Fault> {
    if let Some(fuel) = limits.fuel {
        store.set_fuel(fuel.saturating_sub(fuel_burned)).map_err(Fault::runner)?;
    }
    let memory = memory(store, instance)?;
    let now = memory.data_size(&*store) as u64;
    if memory_bytes > now {
        memory.grow(&mut *store, (memory_bytes - now) / WASM_PAGE_BYTES).map_err(Fault::runner)?;
    }
    Ok(memory)
}

/// Sets each kept global of a fresh instance.
pub(super) fn set_globals(
    store: &mut Store<State>,
    instance: &Instance,
    globals: &[(String, Kept)],
) -> Result<(), Fault> {
    for (name, value) in globals {
        let global =
            instance.get_global(&mut *store, name).ok_or_else(|| Fault::runner(format!("no global {name}")))?;
        let value = match value {
            Kept::I32(value) => Val::I32(*value),
            Kept::I64(value) => Val::I64(*value),
        };
        global.set(&mut *store, value).map_err(Fault::runner)?;
    }
    Ok(())
}

/// Whether `engine` uses Wasmtime's pooling allocator.
#[cfg(feature = "pooling")]
fn pools(engine: &Engine) -> bool {
    engine.pooling_allocator_metrics().is_some()
}

/// Whether `engine` uses Wasmtime's pooling allocator: never without this crate's `pooling` feature, since the
/// runner's own engine (`engine::engine`) allocates on demand and the pooling configuration is not built.
#[cfg(not(feature = "pooling"))]
const fn pools(_engine: &Engine) -> bool {
    false
}

/// Maps `length` bytes of `file` from `offset`, private and copy-on-write, at `address`, replacing what was there.
///
/// # Safety
///
/// `address..address + length` must be memory this process owns, readable and writable, aligned to the host's
/// pages, with no reference to it alive.
#[cfg(unix)]
pub(super) unsafe fn map_private(file: &fs::File, address: *mut u8, length: usize, offset: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const MAP_PRIVATE: i32 = 2;
    const MAP_FIXED: i32 = 0x10;
    unsafe extern "C" {
        fn mmap(address: *mut u8, length: usize, protection: i32, flags: i32, descriptor: i32, offset: i64) -> *mut u8;
    }
    let offset = i64::try_from(offset).map_err(io::Error::other)?;
    // SAFETY: as the caller promises; `mmap` is the platform's own.
    let mapped =
        unsafe { mmap(address, length, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED, file.as_raw_fd(), offset) };
    if mapped != address {
        return Err(io::Error::last_os_error());
    }
    #[cfg(target_os = "linux")]
    memory_file::mapped_over(address);
    Ok(())
}

/// Never called: [`Restore::of_host`] maps nothing on a platform without `mmap`.
#[cfg(not(unix))]
unsafe fn map_private(_file: &fs::File, _address: *mut u8, _length: usize, _offset: u64) -> io::Result<()> {
    Err(io::Error::other("no mmap on this platform"))
}
