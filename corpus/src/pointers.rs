//@ expect: returns
//! Raw pointers, `MaybeUninit`, `mem::swap` and `replace`, a `repr(C)` union, cells and byte views.
#![no_std]

mod support;
use core::cell::{Cell, RefCell};
use core::mem::{self, MaybeUninit};
use core::ptr;
use support::{opaque, out_bool, out_bytes, out_i64, out_u32, out_u64};

#[repr(C)]
union Bits {
    float: f32,
    integer: u32,
    bytes: [u8; 4],
}

#[repr(C)]
struct Header {
    kind: u8,
    length: u16,
    payload: u32,
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let mut values = opaque([10u64, 20, 30, 40]);
    let base = values.as_mut_ptr();
    unsafe {
        ptr::swap(base, base.add(3));
        *base.add(1) += *base.add(2);
        ptr::copy(base, base.add(2), 2);
    }
    for value in values {
        out_u64(value);
    }

    let mut slot = MaybeUninit::<[u32; 4]>::uninit();
    let filled = unsafe {
        for index in 0..4 {
            slot.as_mut_ptr().cast::<u32>().add(index).write(opaque(index as u32 * 7 + 1));
        }
        slot.assume_init()
    };
    out_u32(filled.iter().sum());

    let bits = Bits { float: opaque(-1.5) };
    out_u32(unsafe { bits.integer });
    out_bytes(&unsafe { bits.bytes });
    out_u32(mem::size_of::<Header>() as u32 * 100 + mem::align_of::<Header>() as u32 * 10 + mem::offset_of!(Header, payload) as u32);

    let mut left = opaque(5i64);
    let mut right = opaque(-9i64);
    mem::swap(&mut left, &mut right);
    let old = mem::replace(&mut left, 100);
    out_i64(left + right * 1000 + old * 1_000_000);

    let cell = Cell::new(opaque(3u32));
    cell.set(cell.get() * 5);
    let shared = RefCell::new([1u8, 2]);
    shared.borrow_mut()[1] = cell.replace(0) as u8;
    out_bool(shared.try_borrow_mut().is_ok());
    out_bytes(&*shared.borrow());

    let word = opaque(0x0102_0304u32);
    let view = unsafe { core::slice::from_raw_parts((&raw const word).cast::<u8>(), 4) };
    out_bytes(view);
    let address_gap = unsafe { base.add(3).offset_from(base) };
    address_gap as i64 + old
}
