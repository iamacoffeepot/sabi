//@ expect: returns
//! Exercises stack-slot promotion boundaries with MaybeUninit, union punning, partial overwrites, and unaligned raw pointers.
#![no_std]

mod support;
use core::mem::MaybeUninit;
use core::ptr;
use support::{opaque, out_u32, out_u64};

#[repr(C)]
union Word {
    whole: u64,
    halves: [u32; 2],
    bytes: [u8; 8],
}

#[inline(never)]
fn mutate_through_ptr(ptr: *mut u32, delta: u32) {
    unsafe {
        let old = ptr::read_unaligned(ptr);
        ptr::write_unaligned(ptr, old.wrapping_add(delta));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut slot = MaybeUninit::<[u32; 4]>::uninit();
    let base = slot.as_mut_ptr().cast::<u32>();
    unsafe {
        ptr::write(base.add(0), opaque(0x1122_3344));
        ptr::write(base.add(1), opaque(0x5566_7788));
        ptr::write(base.add(2), opaque(0x99aa_bbcc));
        ptr::write(base.add(3), opaque(0xddee_ff00));
        mutate_through_ptr(base.add(1), opaque(0x0102_0304));
        mutate_through_ptr(base.add(3), opaque(0x1020_3040));
    }
    let arr = unsafe { slot.assume_init() };
    for v in arr {
        out_u32(v);
    }

    let mut u = Word { whole: opaque(0x0123_4567_89ab_cdef_u64) };
    unsafe {
        u.halves[0] = u.halves[0].swap_bytes();
        u.bytes[7] ^= opaque(0x5a);
        let read_back = u.whole;
        out_u64(read_back);
        (read_back as i64) ^ (arr[1] as i64)
    }
}
