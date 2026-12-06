//@ expect: returns
//! `str` and `char` in `core`: UTF-8 decoding and validation, splitting, trimming and parsing.
#![no_std]

mod support;
use support::{opaque, out_bool, out_bytes, out_i64, out_u32};

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let text: &str = opaque("  na\u{ef}ve caf\u{e9}, \u{65e5}\u{672c}\u{8a9e} 42;-17;x;+8  ");
    let trimmed = text.trim();
    out_u32(text.len() as u32 * 1000 + trimmed.chars().count() as u32);
    out_u32(trimmed.chars().filter(|letter| letter.is_alphabetic()).count() as u32);
    out_u32(trimmed.char_indices().filter(|(_, letter)| letter.len_utf8() == 3).map(|(index, _)| index as u32).sum());
    out_bool(trimmed.starts_with("na") && trimmed.contains("caf\u{e9}"));
    out_u32(trimmed.find('\u{672c}').unwrap_or(0) as u32);

    let numbers = trimmed.rsplit(' ').next().unwrap_or("");
    out_bytes(numbers.as_bytes());
    let mut total = 0i64;
    let mut failures = 0u32;
    for field in numbers.split(';') {
        match field.parse::<i64>() {
            Ok(value) => total += value,
            Err(_) => failures += 1,
        }
    }
    out_i64(total);
    out_u32(failures);

    let broken = opaque([0x61u8, 0xe6, 0x97, 0x62]);
    match core::str::from_utf8(&broken) {
        Ok(_) => out_u32(u32::MAX),
        Err(error) => out_u32(error.valid_up_to() as u32),
    }
    let mut encoded = [0u8; 4];
    out_bytes(opaque('\u{1f980}').encode_utf8(&mut encoded).as_bytes());
    out_u32(opaque('\u{df}').to_ascii_uppercase() as u32 + opaque('q').to_ascii_uppercase() as u32);
    out_bool("abc" < opaque("abd") && opaque("Zebra").eq_ignore_ascii_case("zEBRA"));
    total
}
