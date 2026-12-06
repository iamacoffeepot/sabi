//! LEB128 numbers: read at whatever length they were written, written at their shortest.

use crate::Refusal;

/// The longest LEB128 a 64-bit number takes.
const LONGEST_BYTES: usize = 10;

/// Reads an unsigned number at `at` and moves `at` past it.
pub fn read_unsigned(bytes: &[u8], at: &mut usize) -> Result<u64, Refusal> {
    let mut value = 0u64;
    let mut shift = 0u32;
    for _ in 0..LONGEST_BYTES {
        let byte = next(bytes, at)?;
        if shift < 64 {
            value |= u64::from(byte & 0x7f) << shift;
        }
        shift += 7;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(Refusal::unsupported("a number longer than ten bytes"))
}

/// Reads a signed number at `at` and moves `at` past it. A 32-bit number written in five bytes reads as the same
/// value: its top byte's spare bits repeat the sign.
pub fn read_signed(bytes: &[u8], at: &mut usize) -> Result<i64, Refusal> {
    let mut value = 0i64;
    let mut shift = 0u32;
    for _ in 0..LONGEST_BYTES {
        let byte = next(bytes, at)?;
        if shift < 64 {
            value |= i64::from(byte & 0x7f) << shift;
        }
        shift += 7;
        if byte & 0x80 == 0 {
            let negative = byte & 0x40 != 0;
            if negative && shift < 64 {
                value |= -1i64 << shift;
            }
            return Ok(value);
        }
    }
    Err(Refusal::unsupported("a number longer than ten bytes"))
}

/// Reads an unsigned number that must fit 32 bits, as every index does.
pub fn read_index(bytes: &[u8], at: &mut usize) -> Result<u32, Refusal> {
    let value = read_unsigned(bytes, at)?;
    u32::try_from(value).map_err(|_| Refusal::unsupported("an index wider than 32 bits"))
}

/// Writes `value` in as few bytes as it takes.
pub fn write_unsigned(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Writes `value` in as few bytes as it takes: the last byte's sign bit must say what the dropped bits were.
pub fn write_signed(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        let sign_set = byte & 0x40 != 0;
        let rest_is_zeros = value == 0 && !sign_set;
        let rest_is_ones = value == -1 && sign_set;
        if rest_is_zeros || rest_is_ones {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Writes a length-prefixed run of bytes: a section, a body, a name.
pub fn write_sized(out: &mut Vec<u8>, content: &[u8]) {
    write_unsigned(out, content.len() as u64);
    out.extend_from_slice(content);
}

fn next(bytes: &[u8], at: &mut usize) -> Result<u8, Refusal> {
    let byte = *bytes.get(*at).ok_or_else(|| Refusal::unsupported("a number runs past the end of its bytes"))?;
    *at += 1;
    Ok(byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unsigned_bytes(value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        write_unsigned(&mut out, value);
        out
    }

    fn signed_bytes(value: i64) -> Vec<u8> {
        let mut out = Vec::new();
        write_signed(&mut out, value);
        out
    }

    // Each boundary is the last value of one length and the first of the next. A signed number's sign bit is the
    // seventh bit of its last byte, so 63 and -64 still fit one byte while 64 and -65 take two.
    #[test]
    fn shortest_length_at_each_boundary_and_padded_input_shrinks() {
        let unsigned = [(0, 1), (127, 1), (128, 2), (16_383, 2), (16_384, 3), (u64::from(u32::MAX), 5), (u64::MAX, 10)];
        for (value, length) in unsigned {
            let written = unsigned_bytes(value);
            assert_eq!(written.len(), length, "unsigned {value}");
            assert_eq!(read_unsigned(&written, &mut 0).unwrap(), value);
        }

        let signed = [
            (0, 1),
            (63, 1),
            (64, 2),
            (-64, 1),
            (-65, 2),
            (8_191, 2),
            (8_192, 3),
            (-8_192, 2),
            (-8_193, 3),
            (i64::from(i32::MAX), 5),
            (i64::from(i32::MIN), 5),
            (i64::MAX, 10),
            (i64::MIN, 10),
        ];
        for (value, length) in signed {
            let written = signed_bytes(value);
            assert_eq!(written.len(), length, "signed {value}");
            assert_eq!(read_signed(&written, &mut 0).unwrap(), value);
        }

        // What the linker leaves: a relocated index or address padded to five bytes.
        let padded_zero = [0x80, 0x80, 0x80, 0x80, 0x00];
        assert_eq!(unsigned_bytes(read_unsigned(&padded_zero, &mut 0).unwrap()), [0x00]);
        let padded_minus_one = [0xff, 0xff, 0xff, 0xff, 0x7f];
        assert_eq!(signed_bytes(read_signed(&padded_minus_one, &mut 0).unwrap()), [0x7f]);
        let padded_address = [0x80, 0x81, 0x80, 0x80, 0x00];
        assert_eq!(signed_bytes(read_signed(&padded_address, &mut 0).unwrap()), [0x80, 0x01]);
    }
}
