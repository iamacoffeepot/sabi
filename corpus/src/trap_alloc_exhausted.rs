//@ expect: traps
//! The allocator has no more to give: `alloc` reports it through `handle_alloc_error`, which panics in a
//! crate without `std`, and a panic traps.
#![no_std]

extern crate alloc;

mod support;

use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicUsize, Ordering};
use support::{opaque, out_u32};

const HEAP_BYTES: usize = 1024;

struct Bump {
    used_bytes: AtomicUsize,
}

static mut HEAP_SPACE: [u64; HEAP_BYTES / 8] = [0; HEAP_BYTES / 8];

unsafe impl GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let used = self.used_bytes.load(Ordering::Relaxed);
        let start = (used + layout.align() - 1) & !(layout.align() - 1);
        let end = start + layout.size();
        if layout.align() > 8 || end > HEAP_BYTES {
            return core::ptr::null_mut();
        }
        self.used_bytes.store(end, Ordering::Relaxed);
        unsafe { (&raw mut HEAP_SPACE).cast::<u8>().add(start) }
    }

    unsafe fn dealloc(&self, _pointer: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static HEAP: Bump = Bump {
    used_bytes: AtomicUsize::new(0),
};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut values: Vec<u32> = Vec::new();
    for index in 0..opaque(10_000_u32) {
        values.push(index);
    }
    out_u32(values.len() as u32);
    values[opaque(17_usize)] as i64
}
