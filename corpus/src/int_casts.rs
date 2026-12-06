//@ expect: returns
//! Casts between integer widths and signs, and to and from `char` and `bool`.
#![no_std]

mod support;
use support::{opaque, out_bool, out_i64, out_u32, out_u64};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let wide: i64 = opaque(-0x1234_5678_9abc_def0);
    out_i64(wide as i8 as i64);
    out_i64(wide as u8 as i64);
    out_i64(wide as i16 as i64);
    out_i64(wide as u16 as i64);
    out_i64(wide as i32 as i64);
    out_u64(wide as u32 as u64);
    out_u64(wide as usize as u64);

    let small: i8 = opaque(-7);
    out_u64(small as u64);
    out_u32(small as u8 as u32);
    out_i64(small as i16 as i64);

    let letter: char = opaque('\u{1f600}');
    out_u32(letter as u32);
    out_u32(letter as u8 as u32);
    out_u32(opaque(0xe9u8) as char as u32);
    out_bool(char::from_u32(opaque(0xd800)).is_none());
    out_u32(opaque(true) as u32 + opaque(false) as u32);

    let converted: Result<u8, _> = u8::try_from(opaque(300i32));
    out_bool(converted.is_err());
    i64::from(opaque(-5i32)) + i64::from(opaque(250u8))
}
