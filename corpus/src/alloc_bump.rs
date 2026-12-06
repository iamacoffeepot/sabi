//@ expect: returns
//! `alloc` over an allocator of the program's own: `Box`, `Vec`, `String`, `format!`, `BTreeMap`, `Rc`
//! and boxed closures. Nothing the allocator counts is written out: an optimiser may remove an
//! allocation, so only what the collections hold is behaviour.
#![no_std]

extern crate alloc;

mod support;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use support::{opaque, out_byte, out_bytes, out_u32, out_u64};

const HEAP_BYTES: usize = 64 * 1024;

#[repr(C, align(16))]
struct Heap([u8; HEAP_BYTES]);

/// Hands out the heap front to back and never takes anything back.
struct Bump {
    heap: UnsafeCell<Heap>,
    used_bytes: UnsafeCell<usize>,
}

// The module has one thread: nothing else can be inside the allocator.
unsafe impl Sync for Bump {}

unsafe impl GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe {
            let used_bytes = self.used_bytes.get();
            let start = (*used_bytes + layout.align() - 1) & !(layout.align() - 1);
            let end = start + layout.size();
            if end > HEAP_BYTES {
                return core::ptr::null_mut();
            }
            *used_bytes = end;
            self.heap.get().cast::<u8>().add(start)
        }
    }

    unsafe fn dealloc(&self, _pointer: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static HEAP: Bump = Bump {
    heap: UnsafeCell::new(Heap([0; HEAP_BYTES])),
    used_bytes: UnsafeCell::new(0),
};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let boxed: Box<u64> = Box::new(opaque(0x0123_4567_89ab_cdef));
    out_u64(*boxed);

    let mut squares: Vec<u32> = Vec::new();
    for index in 0..opaque(100_u32) {
        squares.push(index * index);
    }
    out_u32(squares.len() as u32);
    out_u32(squares.iter().sum());
    squares.retain(|value| value % 3 == 0);
    out_u32(squares.len() as u32);
    squares.sort_by(|left, right| right.cmp(left));
    out_u32(squares[0]);

    let mut text = String::new();
    for word in ["alpha", "beta", "gamma"] {
        if !text.is_empty() {
            text.push_str(", ");
        }
        text.push_str(word);
    }
    let text = text.to_uppercase();
    out_bytes(text.as_bytes());
    let formatted = alloc::format!("{}-{:>5}-{:#x}", opaque(7_i32), "ab", opaque(255_u32));
    out_bytes(formatted.as_bytes());

    let mut counts: BTreeMap<u8, u32> = BTreeMap::new();
    for byte in b"the quick brown fox jumps over the lazy dog" {
        *counts.entry(*byte).or_insert(0) += 1;
    }
    out_u32(counts.len() as u32);
    for (byte, count) in counts.iter().take(5) {
        out_byte(*byte);
        out_u32(*count);
    }

    let shared = Rc::new(Vec::from([1_u8, 2, 3]));
    let other = Rc::clone(&shared);
    out_u32(Rc::strong_count(&shared) as u32);
    drop(other);
    out_u32(Rc::strong_count(&shared) as u32);
    out_bytes(&shared);

    let lengths: Box<[u16]> = squares.iter().map(|value| *value as u16).collect();
    let functions: Vec<Box<dyn Fn(u32) -> u32>> = alloc::vec![
        Box::new(|value| value + 1),
        Box::new(move |value| value * lengths.len() as u32),
    ];
    out_u32(functions.iter().fold(opaque(3), |value, function| function(value)));
    text.len() as i64
}
