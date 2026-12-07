//! A program's memory as a file the kernel holds.
//!
//! An engine built for kept programs ([`crate::engine::engine_for_kept`]) makes each instance's memory here: a
//! shared mapping of an anonymous file in memory (`memfd_create`), so the file is the memory, page for page, at
//! every moment. A program kept from such an instance needs no copy of its memory. The file itself is the image,
//! mapped private and copy-on-write into each instance the kept program is given to ([`crate::snapshot`]).
//!
//! That holds only while the instance the file belongs to is not called: a private mapping shows what the file's
//! owner writes to a page until the mapping has written that page itself. [`Lends`] says whether anything has a
//! program's memory file as its image, and the runner does not call a program while something has
//! ([`crate::parts::call`]).
//!
//! A memory is its file until something else is mapped over any of it ([`mapped_over`]), as a kept program's
//! image is over the memory of the instance it is given to. A program kept from a memory that is no longer its
//! file is kept by copying.
//!
//! The mapping constants are Linux's on x86-64 and 64-bit Arm.

use std::collections::BTreeMap;
use std::ffi::{CStr, c_char, c_int, c_uint};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use wasmtime::{LinearMemory, MemoryCreator, MemoryType};

const PROT_NONE: i32 = 0;
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_SHARED: i32 = 1;
const MAP_PRIVATE: i32 = 2;
const MAP_FIXED: i32 = 0x10;
const MAP_ANONYMOUS: i32 = 0x20;

/// What `mmap` answers when it maps nothing.
const MAP_FAILED: usize = usize::MAX;

unsafe extern "C" {
    fn memfd_create(name: *const c_char, flags: c_uint) -> c_int;
    fn mmap(address: *mut u8, length: usize, protection: i32, flags: i32, descriptor: i32, offset: i64) -> *mut u8;
    fn munmap(address: *mut u8, length: usize) -> i32;
    fn mprotect(address: *mut u8, length: usize, protection: i32) -> i32;
}

/// An empty anonymous file in memory, called `name` where the kernel lists it: it has no name in any file system,
/// and is gone when nothing holds or maps it.
///
/// # Errors
///
/// The kernel's, when it makes no file.
pub fn anonymous_file(name: &CStr) -> io::Result<fs::File> {
    /// The descriptor is not passed on to a program the runner starts.
    const CLOSE_ON_EXEC: c_uint = 1;
    // SAFETY: the name is a string that ends in a zero byte and lives for the call, which only makes a descriptor.
    let descriptor = unsafe { memfd_create(name.as_ptr(), CLOSE_ON_EXEC) };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor was made just now and nothing else owns it.
    Ok(unsafe { fs::File::from_raw_fd(descriptor) })
}

/// Every memory made here that is still its file, by the address it starts at: how far it may grow, and the file.
static WHOLE: Mutex<BTreeMap<usize, (usize, Arc<fs::File>)>> = Mutex::new(BTreeMap::new());

fn whole() -> MutexGuard<'static, BTreeMap<usize, (usize, Arc<fs::File>)>> {
    WHOLE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The file that is the memory starting at `base`: none when the memory was not made here, or something has been
/// mapped over part of it since.
pub fn file_of(base: *const u8) -> Option<Arc<fs::File>> {
    whole().get(&base.addr()).map(|(_, file)| Arc::clone(file))
}

/// Records that something else was mapped at `address`: a memory made here that reaches the address is no longer
/// its file.
pub fn mapped_over(address: *const u8) {
    let address = address.addr();
    let mut whole = whole();
    let reaches = |(base, (capacity_bytes, _)): (&usize, &(usize, Arc<fs::File>))| address - base < *capacity_bytes;
    let memory = whole.range(..=address).next_back().filter(|memory| reaches(*memory)).map(|(base, _)| *base);
    if let Some(base) = memory {
        whole.remove(&base);
    }
}

/// Whether anything has a program's memory file as its image.
#[derive(Debug, Default)]
pub struct Lends(Arc<()>);

/// Something that has a program's memory file as its image, for as long as this is held.
#[derive(Debug, Clone)]
pub struct Lent {
    #[expect(dead_code, reason = "held, and counted by the `Lends` it came from")]
    held: Arc<()>,
}

impl Lends {
    /// A holder of this program's memory file.
    pub fn lend(&self) -> Lent {
        Lent { held: Arc::clone(&self.0) }
    }

    /// Whether a holder is alive.
    pub fn any(&self) -> bool {
        Arc::strong_count(&self.0) > 1
    }
}

/// Makes each memory of an engine a file the kernel holds.
pub struct FileMemories;

// SAFETY: a memory made here is what the engine's compiled code relies on. Its start never moves; everything from
// its accessible bytes to the end of the guard after what the engine reserves is mapped without access, so a read
// or write past the accessible bytes faults; and it starts as zeros, as a new file does.
unsafe impl MemoryCreator for FileMemories {
    fn new_memory(
        &self,
        _ty: MemoryType,
        minimum: usize,
        _maximum: Option<usize>,
        reserved_size_in_bytes: Option<usize>,
        guard_size_in_bytes: usize,
    ) -> Result<Box<dyn LinearMemory>, String> {
        let Some(capacity_bytes) = reserved_size_in_bytes else {
            return Err("the engine reserves no room for a memory that is a file".to_string());
        };
        let mut memory =
            FileMemory::reserved(capacity_bytes, guard_size_in_bytes).map_err(|error| error.to_string())?;
        memory.grow(minimum).map_err(|error| error.to_string())?;

        whole().insert(memory.base.addr(), (capacity_bytes, Arc::clone(&memory.file)));
        Ok(Box::new(memory))
    }
}

/// One memory: a guard without access, a shared mapping of its file as long as the memory may ever grow, and a
/// guard again. The file is that long from the start and holds no page until one is written; the mapping has no
/// access but to the memory's accessible bytes, so growing the memory is one change of protection.
struct FileMemory {
    /// Where everything reserved starts: the guard before the memory.
    reserved: *mut u8,
    reserved_bytes: usize,
    /// Where the memory starts.
    base: *mut u8,
    /// How far the memory may grow.
    capacity_bytes: usize,
    /// The accessible bytes.
    bytes: usize,
    file: Arc<fs::File>,
}

// SAFETY: the pointers are into a mapping this value alone owns and unmaps. The engine alone reaches the memory
// through them, and guards it as it guards any instance's memory.
unsafe impl Send for FileMemory {}
// SAFETY: as above; a shared reference reads only the value's own fields.
unsafe impl Sync for FileMemory {}

impl FileMemory {
    /// A memory of no accessible bytes, with room reserved to grow to `capacity_bytes` and `guard_bytes` of guard
    /// on either side.
    fn reserved(capacity_bytes: usize, guard_bytes: usize) -> io::Result<Self> {
        let file = anonymous_file(c"wasm-rustc-program-memory")?;
        let reserved_bytes =
            guard_bytes
                .checked_add(capacity_bytes)
                .and_then(|bytes| bytes.checked_add(guard_bytes))
                .ok_or_else(|| io::Error::other("a memory's reservation is larger than the address space"))?;

        // SAFETY: asks for address space nothing has, mapped without access; no existing mapping is touched.
        let reserved = unsafe { mmap(ptr::null_mut(), reserved_bytes, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0) };
        if reserved.addr() == MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        // From here the reservation is this value's, which unmaps it when it is dropped.
        // SAFETY: `guard_bytes` is within the `reserved_bytes` just mapped at `reserved`.
        let base = unsafe { reserved.add(guard_bytes) };
        let memory = Self { reserved, reserved_bytes, base, capacity_bytes, bytes: 0, file: Arc::new(file) };

        memory.file.set_len(capacity_bytes as u64)?;
        // SAFETY: the range is the middle of the reservation just made, which nothing refers to yet; it becomes
        // a mapping of the file, still without access.
        let mapped =
            unsafe { mmap(base, capacity_bytes, PROT_NONE, MAP_SHARED | MAP_FIXED, memory.file.as_raw_fd(), 0) };
        if mapped != base {
            return Err(io::Error::last_os_error());
        }
        Ok(memory)
    }

    /// Makes `new_bytes` accessible: the bytes past those accessible now are given access. A memory never
    /// shrinks.
    fn grow(&mut self, new_bytes: usize) -> io::Result<()> {
        if new_bytes <= self.bytes {
            return Ok(());
        }
        if new_bytes > self.capacity_bytes {
            return Err(io::Error::other("a memory grown past the room reserved for it"));
        }

        // SAFETY: `bytes` is within the capacity mapped from `base`.
        let grown = unsafe { self.base.add(self.bytes) };
        // SAFETY: the range lies in this memory's mapping of its file, past its accessible bytes; giving it access
        // moves nothing and takes access from nothing.
        let protected = unsafe { mprotect(grown, new_bytes - self.bytes, PROT_READ | PROT_WRITE) };
        if protected != 0 {
            return Err(io::Error::last_os_error());
        }
        self.bytes = new_bytes;
        Ok(())
    }
}

// SAFETY: `as_ptr` is the same address for the memory's whole life, `byte_size` bytes from it are accessible and
// no more, and growth up to `byte_capacity` stays in the reservation made at the start (`FileMemory::grow`).
unsafe impl LinearMemory for FileMemory {
    fn byte_size(&self) -> usize {
        self.bytes
    }

    fn byte_capacity(&self) -> usize {
        self.capacity_bytes
    }

    fn grow_to(&mut self, new_size: usize) -> wasmtime::Result<()> {
        self.grow(new_size).map_err(wasmtime::Error::new)
    }

    fn as_ptr(&self) -> *mut u8 {
        self.base
    }
}

impl Drop for FileMemory {
    fn drop(&mut self) {
        whole().remove(&self.base.addr());
        // SAFETY: the reservation was mapped by `reserved` and is unmapped once, here; the engine drops a memory
        // after the last use of its instance. A failure leaves address space mapped and nothing else.
        unsafe { munmap(self.reserved, self.reserved_bytes) };
    }
}
