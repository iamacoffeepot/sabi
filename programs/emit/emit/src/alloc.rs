//! Single-threaded segregated free-list allocator for `wasm32` program guests.
//!
//! `wasm32-wasip1` programs run single-threaded in an isolated linear memory that is reclaimed
//! wholesale when the instance exits. Power-of-two size classes (`8` bytes through `16 MiB`) give
//! `O(1)` allocation and reuse without locks, metadata headers, or coalescing, while keeping peak
//! linear memory bounded across Cranelift compilation churn.

#[cfg(target_arch = "wasm32")]
use core::alloc::GlobalAlloc;
use core::alloc::Layout;
use core::cell::UnsafeCell;
use core::ptr::null_mut;

/// WebAssembly linear memory page size in bytes.
const WASM_PAGE_BYTES: usize = 65_536;

/// Minimum pages requested per `memory.grow` call (`4 MiB`), amortizing host traps.
const MIN_GROW_PAGES: usize = 64;

/// Smallest segregated slot size in bytes (also covers 64-bit intrusive free-list links in tests).
const MIN_SLOT_BYTES: usize = 8;

/// Log2 of [`MIN_SLOT_BYTES`].
const MIN_SLOT_SHIFT: usize = 3;

/// Number of power-of-two size classes: `2^3` (`8` bytes) through `2^24` (`16 MiB`).
const NUM_CLASSES: usize = 22;

/// Highest alignment served from segregated free lists.
///
/// Slots of `slot_bytes <= MAX_CLASS_ALIGN_BYTES` are bumped aligned to `slot_bytes`; larger
/// classes are bumped aligned to `MAX_CLASS_ALIGN_BYTES`. Requests needing stricter alignment
/// bypass the free lists so a popped slot can never be under-aligned.
const MAX_CLASS_ALIGN_BYTES: usize = 4_096;

/// Backing page source for [`SlabAlloc`].
///
/// # Safety
///
/// `grow(pages)` must return `None` or a non-overlapping writable byte range `[base, limit)` of
/// at least `pages * WASM_PAGE_BYTES` bytes with `base > 0` and valid for the allocator's
/// lifetime.
pub unsafe trait Pages {
    /// Requests `pages` additional WebAssembly pages and returns `(base_address, limit_address)`.
    fn grow(&mut self, pages: usize) -> Option<(usize, usize)>;
}

/// WebAssembly `memory.grow` page source for `wasm32` guests.
#[cfg(target_arch = "wasm32")]
pub struct WasmPages;

#[cfg(target_arch = "wasm32")]
// SAFETY: `memory.grow` returns disjoint linear memory pages valid until instance exit, starting
// above page 0 (static data and stack occupy the initial pages).
unsafe impl Pages for WasmPages {
    #[inline]
    fn grow(&mut self, pages: usize) -> Option<(usize, usize)> {
        let previous_pages = core::arch::wasm32::memory_grow::<0>(pages);
        if previous_pages == usize::MAX {
            return None;
        }
        let base_bytes = previous_pages.checked_mul(WASM_PAGE_BYTES)?;
        let grown_bytes = pages.checked_mul(WASM_PAGE_BYTES)?;
        let limit_bytes = base_bytes.checked_add(grown_bytes)?;
        if base_bytes == 0 {
            return None;
        }
        Some((base_bytes, limit_bytes))
    }
}

/// Global allocator type for `wasm32-wasip1` binaries.
#[cfg(target_arch = "wasm32")]
pub type WasmSlabAlloc = SlabAlloc<WasmPages>;

#[cfg(target_arch = "wasm32")]
impl WasmSlabAlloc {
    /// Creates an empty allocator backed by WebAssembly linear memory.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_pages(WasmPages)
    }
}

#[cfg(target_arch = "wasm32")]
impl Default for WasmSlabAlloc {
    fn default() -> Self {
        Self::new()
    }
}

struct Inner<P> {
    free_lists: [*mut u8; NUM_CLASSES],
    cursor_bytes: usize,
    limit_bytes: usize,
    pages: P,
}

/// Segregated power-of-two free-list allocator parameterized over its page source.
pub struct SlabAlloc<P> {
    inner: UnsafeCell<Inner<P>>,
}

// SAFETY: `wasm32-wasip1` without atomics is strictly single-threaded; host tests never share a
// `SlabAlloc` across threads.
#[cfg(target_arch = "wasm32")]
unsafe impl Sync for SlabAlloc<WasmPages> {}

impl<P> SlabAlloc<P> {
    /// Creates an empty allocator backed by `pages`.
    #[must_use]
    pub const fn with_pages(pages: P) -> Self {
        Self {
            inner: UnsafeCell::new(Inner {
                free_lists: [null_mut(); NUM_CLASSES],
                cursor_bytes: 0,
                limit_bytes: 0,
                pages,
            }),
        }
    }
}

/// Maps `(size_bytes, align_bytes)` to `(class_index, slot_bytes)` when eligible for free-list reuse.
#[inline]
fn size_class(size_bytes: usize, align_bytes: usize) -> Option<(usize, usize)> {
    if align_bytes > MAX_CLASS_ALIGN_BYTES {
        return None;
    }
    let needed_bytes = size_bytes.max(align_bytes).max(MIN_SLOT_BYTES);
    let slot_bytes = needed_bytes.checked_next_power_of_two()?;
    let shift = slot_bytes.trailing_zeros() as usize;
    let class_index = shift.saturating_sub(MIN_SLOT_SHIFT);
    if class_index < NUM_CLASSES {
        Some((class_index, slot_bytes))
    } else {
        None
    }
}

/// Aligns `address_bytes` up to `align_bytes` (a power of two), returning `None` on overflow.
#[inline]
fn align_up(address_bytes: usize, align_bytes: usize) -> Option<usize> {
    let mask = align_bytes - 1;
    address_bytes.checked_add(mask).map(|value| value & !mask)
}

impl<P: Pages> SlabAlloc<P> {
    #[inline]
    fn bump(inner: &mut Inner<P>, size_bytes: usize, align_bytes: usize) -> *mut u8 {
        if inner.cursor_bytes != 0
            && let Some(aligned_bytes) = align_up(inner.cursor_bytes, align_bytes)
            && let Some(next_bytes) = aligned_bytes.checked_add(size_bytes)
            && next_bytes <= inner.limit_bytes
        {
            inner.cursor_bytes = next_bytes;
            return aligned_bytes as *mut u8;
        }
        Self::grow_and_bump(inner, size_bytes, align_bytes).unwrap_or(null_mut())
    }

    #[cold]
    fn grow_and_bump(inner: &mut Inner<P>, size_bytes: usize, align_bytes: usize) -> Option<*mut u8> {
        let exact_bytes = size_bytes.checked_add(align_bytes - 1)?;
        let exact_pages = exact_bytes.div_ceil(WASM_PAGE_BYTES).max(1);
        let wanted_pages = exact_pages.max(MIN_GROW_PAGES);

        let (base_bytes, limit_bytes) = match inner.pages.grow(wanted_pages) {
            Some(range) => range,
            None if wanted_pages > exact_pages => inner.pages.grow(exact_pages)?,
            None => return None,
        };

        let start_bytes = if base_bytes == inner.limit_bytes && inner.cursor_bytes != 0 {
            inner.cursor_bytes
        } else {
            base_bytes
        };

        if let Some(aligned_bytes) = align_up(start_bytes, align_bytes)
            && aligned_bytes != 0
            && let Some(next_bytes) = aligned_bytes.checked_add(size_bytes)
            && next_bytes <= limit_bytes
        {
            inner.cursor_bytes = next_bytes;
            inner.limit_bytes = limit_bytes;
            return Some(aligned_bytes as *mut u8);
        }

        let aligned_bytes = align_up(base_bytes, align_bytes)?;
        if aligned_bytes == 0 {
            return None;
        }
        let next_bytes = aligned_bytes.checked_add(size_bytes)?;
        if next_bytes > limit_bytes {
            return None;
        }
        inner.cursor_bytes = next_bytes;
        inner.limit_bytes = limit_bytes;
        Some(aligned_bytes as *mut u8)
    }

    /// Allocates memory matching `layout`, returning null on OOM.
    ///
    /// # Safety
    ///
    /// Caller must uphold [`GlobalAlloc::alloc`] invariants (`layout.size() > 0`, no concurrent access).
    #[inline]
    pub unsafe fn alloc_layout(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Single-threaded guest (or exclusive test owner) ensures unique mutable access.
        let inner = unsafe { &mut *self.inner.get() };
        let size_bytes = layout.size();
        let align_bytes = layout.align().max(MIN_SLOT_BYTES);

        if let Some((class_index, slot_bytes)) = size_class(size_bytes, align_bytes) {
            let head = inner.free_lists[class_index];
            if !head.is_null() {
                // SAFETY: `head` came from a previously freed slot of at least `MIN_SLOT_BYTES`
                // bytes aligned to at least `MIN_SLOT_BYTES`, holding the next free-list link.
                inner.free_lists[class_index] = unsafe { *(head.cast::<*mut u8>()) };
                return head;
            }
            let slot_align_bytes = slot_bytes.min(MAX_CLASS_ALIGN_BYTES);
            return Self::bump(inner, slot_bytes, slot_align_bytes);
        }

        Self::bump(inner, size_bytes, align_bytes)
    }

    /// Deallocates `ptr` previously returned by [`Self::alloc_layout`] with `layout`.
    ///
    /// # Safety
    ///
    /// Caller must uphold [`GlobalAlloc::dealloc`] invariants.
    #[inline]
    pub unsafe fn dealloc_layout(&self, ptr: *mut u8, layout: Layout) {
        if ptr.is_null() {
            return;
        }
        // SAFETY: Single-threaded guest (or exclusive test owner) ensures unique mutable access.
        let inner = unsafe { &mut *self.inner.get() };
        let align_bytes = layout.align().max(MIN_SLOT_BYTES);
        if let Some((class_index, _)) = size_class(layout.size(), align_bytes) {
            // SAFETY: `ptr` is valid for at least `MIN_SLOT_BYTES` bytes and aligned to at least
            // `MIN_SLOT_BYTES`, and is no longer referenced by the caller.
            unsafe {
                *(ptr.cast::<*mut u8>()) = inner.free_lists[class_index];
            }
            inner.free_lists[class_index] = ptr;
        }
    }

    /// Resizes `ptr` from `layout` to `new_size_bytes`.
    ///
    /// # Safety
    ///
    /// Caller must uphold [`GlobalAlloc::realloc`] invariants.
    #[inline]
    pub unsafe fn realloc_layout(&self, ptr: *mut u8, layout: Layout, new_size_bytes: usize) -> *mut u8 {
        let old_size_bytes = layout.size();
        let align_bytes = layout.align().max(MIN_SLOT_BYTES);
        if let Some((old_class, _)) = size_class(old_size_bytes, align_bytes)
            && let Some((new_class, _)) = size_class(new_size_bytes, align_bytes)
            && old_class == new_class
        {
            return ptr;
        }

        let Ok(new_layout) = Layout::from_size_align(new_size_bytes, layout.align()) else {
            return null_mut();
        };
        // SAFETY: Caller guarantees `new_size_bytes > 0` and valid alignment.
        let new_ptr = unsafe { self.alloc_layout(new_layout) };
        if !new_ptr.is_null() {
            let copy_bytes = old_size_bytes.min(new_size_bytes);
            // SAFETY: `ptr` and `new_ptr` are non-overlapping valid allocations of at least `copy_bytes`.
            unsafe {
                core::ptr::copy_nonoverlapping(ptr, new_ptr, copy_bytes);
                self.dealloc_layout(ptr, layout);
            }
        }
        new_ptr
    }
}

// SAFETY: Delegates directly to `alloc_layout`, `dealloc_layout`, and `realloc_layout` under the
// single-threaded `wasm32` guarantee.
#[cfg(target_arch = "wasm32")]
unsafe impl GlobalAlloc for SlabAlloc<WasmPages> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::alloc` invariants.
        unsafe { self.alloc_layout(layout) }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` invariants.
        unsafe { self.dealloc_layout(ptr, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size_bytes: usize) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::realloc` invariants.
        unsafe { self.realloc_layout(ptr, layout, new_size_bytes) }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_CLASS_ALIGN_BYTES, Pages, SlabAlloc, WASM_PAGE_BYTES, size_class};
    use core::alloc::Layout;

    /// In-memory page arena backed by a fixed buffer so host tests can exercise `SlabAlloc`
    /// including exact-page fallback and OOM behavior.
    struct ArenaPages {
        storage: Vec<u8>,
        used_pages: usize,
        max_pages: usize,
    }

    impl ArenaPages {
        fn new(max_pages: usize) -> Self {
            Self { storage: vec![0u8; max_pages * WASM_PAGE_BYTES], used_pages: 0, max_pages }
        }

        fn used_pages(&self) -> usize {
            self.used_pages
        }
    }

    // SAFETY: Each `grow` hands out a disjoint slice of `self.storage` that lives as long as
    // `ArenaPages` (and never moves because `self.storage` is never resized).
    unsafe impl Pages for ArenaPages {
        fn grow(&mut self, pages: usize) -> Option<(usize, usize)> {
            let next_pages = self.used_pages.checked_add(pages)?;
            if next_pages > self.max_pages {
                return None;
            }
            let base_address = self.storage.as_mut_ptr() as usize + self.used_pages * WASM_PAGE_BYTES;
            let limit_address = base_address + pages * WASM_PAGE_BYTES;
            self.used_pages = next_pages;
            Some((base_address, limit_address))
        }
    }

    #[test]
    fn high_alignment_never_reuses_under_aligned_free_list_slot() {
        // Catches: a slot bumped at 4096-byte alignment in class 8192 being popped later for an
        // 8192-byte-aligned request.
        let alloc = SlabAlloc::with_pages(ArenaPages::new(128));
        let low_align = Layout::from_size_align(8_192, 8).expect("valid layout");
        let high_align = Layout::from_size_align(8_192, 8_192).expect("valid layout");
        assert!(size_class(8_192, 8).is_some());
        assert!(size_class(8_192, 8_192).is_none());

        // SAFETY: Single-threaded test owns `alloc`.
        unsafe {
            let first = alloc.alloc_layout(low_align);
            assert!(!first.is_null());
            assert_eq!(first as usize % MAX_CLASS_ALIGN_BYTES, 0);
            alloc.dealloc_layout(first, low_align);

            let second = alloc.alloc_layout(high_align);
            assert!(!second.is_null());
            assert_eq!(second as usize % 8_192, 0);
            assert_ne!(first, second);
            alloc.dealloc_layout(second, high_align);
        }
    }

    #[test]
    fn realloc_preserves_bytes_across_in_place_grow_and_shrink() {
        let alloc = SlabAlloc::with_pages(ArenaPages::new(128));
        let layout = Layout::from_size_align(20, 8).expect("valid layout");

        // SAFETY: Single-threaded test owns `alloc`.
        unsafe {
            let ptr = alloc.alloc_layout(layout);
            assert!(!ptr.is_null());
            for index in 0..20usize {
                ptr.add(index).write(index as u8 + 1);
            }

            // Same size class (32 bytes): stays in place.
            let same = alloc.realloc_layout(ptr, layout, 28);
            assert_eq!(same, ptr);
            for index in 0..20usize {
                assert_eq!(same.add(index).read(), index as u8 + 1);
            }
            for index in 20..28usize {
                same.add(index).write(index as u8 + 1);
            }

            // Larger size class (512 bytes): copies all 28 bytes.
            let layout_28 = Layout::from_size_align(28, 8).expect("valid layout");
            let grown = alloc.realloc_layout(same, layout_28, 400);
            assert!(!grown.is_null());
            assert_ne!(grown, same);
            for index in 0..28usize {
                assert_eq!(grown.add(index).read(), index as u8 + 1);
            }

            // Shrink across classes (16 bytes): preserves prefix.
            let layout_400 = Layout::from_size_align(400, 8).expect("valid layout");
            let shrunk = alloc.realloc_layout(grown, layout_400, 12);
            assert!(!shrunk.is_null());
            for index in 0..12usize {
                assert_eq!(shrunk.add(index).read(), index as u8 + 1);
            }
            alloc.dealloc_layout(shrunk, Layout::from_size_align(12, 8).expect("valid layout"));
        }
    }

    #[test]
    fn oom_falls_back_to_exact_pages_and_leaves_realloc_source_intact() {
        // Only 4 pages available (< MIN_GROW_PAGES = 64), forcing the exact-page fallback path.
        let alloc = SlabAlloc::with_pages(ArenaPages::new(4));
        let layout = Layout::from_size_align(1_024, 16).expect("valid layout");

        // SAFETY: Single-threaded test owns `alloc`.
        unsafe {
            let ptr = alloc.alloc_layout(layout);
            assert!(!ptr.is_null());
            core::ptr::write_bytes(ptr, 0xA5, 1_024);

            // Request more than the entire 4-page arena: must return null and keep `ptr` intact.
            let failed = alloc.realloc_layout(ptr, layout, 5 * WASM_PAGE_BYTES);
            assert!(failed.is_null());
            for index in 0..1_024usize {
                assert_eq!(ptr.add(index).read(), 0xA5);
            }
            alloc.dealloc_layout(ptr, layout);
        }
    }

    #[test]
    fn randomized_alloc_realloc_dealloc_never_overlaps_or_corrupts_bytes() {
        let alloc = SlabAlloc::with_pages(ArenaPages::new(256));
        let mut live: Vec<(*mut u8, Layout, u8)> = Vec::new();
        let mut state: u64 = 0x5EED_CAFE_1234_5678;
        let mut next_u64 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };

        let aligns = [1usize, 2, 4, 8, 16, 32, 64, 256, 4_096, 8_192];

        // SAFETY: Single-threaded test owns `alloc` and tracks every live allocation.
        unsafe {
            for step in 0..4_000usize {
                let action = next_u64() % 10;
                if live.is_empty() || (action < 5 && live.len() < 128) {
                    let align_bytes = aligns[(next_u64() as usize) % aligns.len()];
                    let raw_size = match next_u64() % 6 {
                        0 => (next_u64() as usize % 32) + 1,
                        1 => (next_u64() as usize % 256) + 1,
                        2 => (next_u64() as usize % 4_096) + 1,
                        3 => (next_u64() as usize % 32_768) + 1,
                        _ => (next_u64() as usize % 512) + 1,
                    };
                    let layout = Layout::from_size_align(raw_size, align_bytes).expect("valid layout");
                    let ptr = alloc.alloc_layout(layout);
                    assert!(!ptr.is_null(), "unexpected OOM at step {step}");
                    assert_eq!(ptr as usize % align_bytes, 0, "misaligned pointer for align {align_bytes}");

                    // Verify non-overlap with all currently live allocations.
                    let start = ptr as usize;
                    let end = start + layout.size();
                    for &(other_ptr, other_layout, _) in &live {
                        let other_start = other_ptr as usize;
                        let other_end = other_start + other_layout.size();
                        assert!(end <= other_start || other_end <= start, "overlapping allocations at step {step}");
                    }

                    let tag = ((step % 251) + 1) as u8;
                    core::ptr::write_bytes(ptr, tag, layout.size());
                    live.push((ptr, layout, tag));
                } else if action < 8 {
                    let index = (next_u64() as usize) % live.len();
                    let (ptr, layout, tag) = live[index];
                    let slice = core::slice::from_raw_parts(ptr, layout.size());
                    assert!(slice.iter().all(|&byte| byte == tag), "corrupted bytes before realloc at step {step}");

                    let new_size_bytes = ((next_u64() as usize) % 8_192) + 1;
                    let new_ptr = alloc.realloc_layout(ptr, layout, new_size_bytes);
                    assert!(!new_ptr.is_null(), "unexpected realloc OOM at step {step}");
                    assert_eq!(new_ptr as usize % layout.align(), 0);

                    let preserved_bytes = layout.size().min(new_size_bytes);
                    let preserved = core::slice::from_raw_parts(new_ptr, preserved_bytes);
                    assert!(preserved.iter().all(|&byte| byte == tag), "corrupted bytes after realloc at step {step}");
                    core::ptr::write_bytes(new_ptr, tag, new_size_bytes);

                    let new_layout = Layout::from_size_align(new_size_bytes, layout.align()).expect("valid layout");
                    live[index] = (new_ptr, new_layout, tag);
                } else {
                    let index = (next_u64() as usize) % live.len();
                    let (ptr, layout, tag) = live.swap_remove(index);
                    let slice = core::slice::from_raw_parts(ptr, layout.size());
                    assert!(slice.iter().all(|&byte| byte == tag), "corrupted bytes before dealloc at step {step}");
                    alloc.dealloc_layout(ptr, layout);
                }
            }

            // Free all remaining allocations and confirm free-list reuse keeps page usage bounded.
            for (ptr, layout, tag) in live.drain(..) {
                let slice = core::slice::from_raw_parts(ptr, layout.size());
                assert!(slice.iter().all(|&byte| byte == tag));
                alloc.dealloc_layout(ptr, layout);
            }

            let pages_before_reuse = (&*alloc.inner.get()).pages.used_pages();
            let reuse_layout = Layout::from_size_align(128, 16).expect("valid layout");
            for _ in 0..1_000 {
                let ptr = alloc.alloc_layout(reuse_layout);
                assert!(!ptr.is_null());
                alloc.dealloc_layout(ptr, reuse_layout);
            }
            assert_eq!((&*alloc.inner.get()).pages.used_pages(), pages_before_reuse);
        }
    }
}
