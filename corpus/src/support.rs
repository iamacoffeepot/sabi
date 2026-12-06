//! Shared by every program under `corpus/src`: the output buffer, the two exports the differential
//! harness reads it through, and the panic handler. Each program adds `rp_main`.
#![allow(dead_code)]

use core::panic::PanicInfo;

const CAPACITY_BYTES: usize = 4096;

static mut OUT: [u8; CAPACITY_BYTES] = [0; CAPACITY_BYTES];
static mut OUT_LEN: usize = 0;

/// A panic traps: the harness compares "trapped or not", never a panic message.
#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

fn written_len() -> usize {
    unsafe { (&raw const OUT_LEN).read() }
}

pub fn out_byte(value: u8) {
    let len = written_len();
    if len >= CAPACITY_BYTES {
        core::arch::wasm32::unreachable()
    }
    unsafe {
        (&raw mut OUT).cast::<u8>().add(len).write(value);
        (&raw mut OUT_LEN).write(len + 1);
    }
}

pub fn out_bytes(values: &[u8]) {
    for value in values {
        out_byte(*value);
    }
}

pub fn out_bool(value: bool) {
    out_byte(value as u8);
}

pub fn out_u32(value: u32) {
    out_bytes(&value.to_le_bytes());
}

pub fn out_u64(value: u64) {
    out_bytes(&value.to_le_bytes());
}

pub fn out_i64(value: i64) {
    out_bytes(&value.to_le_bytes());
}

pub fn out_u128(value: u128) {
    out_bytes(&value.to_le_bytes());
}

pub fn out_i128(value: i128) {
    out_bytes(&value.to_le_bytes());
}

/// Every NaN is written as the one quiet NaN, so two sides agree when both say "is NaN".
pub fn out_f32(value: f32) {
    let bits = if value.is_nan() { 0x7fc0_0000 } else { value.to_bits() };
    out_u32(bits);
}

/// Every NaN is written as the one quiet NaN, so two sides agree when both say "is NaN".
pub fn out_f64(value: f64) {
    let bits = if value.is_nan() { 0x7ff8_0000_0000_0000 } else { value.to_bits() };
    out_u64(bits);
}

/// Hides a value from constant folding, so the operation on it is compiled and not precomputed.
#[inline(never)]
pub fn opaque<T>(value: T) -> T {
    core::hint::black_box(value)
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_out_len() -> u32 {
    written_len() as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_out_byte(index: u32) -> u32 {
    let index = index as usize;
    if index >= written_len() {
        return 0xee;
    }
    unsafe { (&raw const OUT).cast::<u8>().add(index).read() as u32 }
}
