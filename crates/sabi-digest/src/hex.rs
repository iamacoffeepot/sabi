//! Lowercase hex, the one spelling of a digest.

use crate::DIGEST_BYTES;

const DIGITS: &[u8; 16] = b"0123456789abcdef";

pub fn encode(bytes: &[u8; DIGEST_BYTES]) -> [u8; DIGEST_BYTES * 2] {
    let mut out = [0_u8; DIGEST_BYTES * 2];
    for (index, byte) in bytes.iter().enumerate() {
        out[index * 2] = DIGITS[usize::from(byte >> 4)];
        out[index * 2 + 1] = DIGITS[usize::from(byte & 0x0f)];
    }
    out
}

pub fn decode(text: &str) -> Option<[u8; DIGEST_BYTES]> {
    let digits = text.as_bytes();
    if digits.len() != DIGEST_BYTES * 2 {
        return None;
    }

    let mut out = [0_u8; DIGEST_BYTES];
    for (index, pair) in digits.as_chunks::<2>().0.iter().enumerate() {
        out[index] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(out)
}

/// The value of one lowercase hex digit. Uppercase is refused so that a digest has one spelling.
fn nibble(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}
