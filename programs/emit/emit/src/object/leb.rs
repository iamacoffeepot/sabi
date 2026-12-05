//! LEB128, the variable-length integers of the WASM binary format and of DWARF: seven bits a byte, low bits first,
//! the top bit set on every byte but the last.

pub(super) fn unsigned(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

pub(super) fn signed(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        let sign_bit_set = low & 0x40 != 0;
        let ends_positive = value == 0 && !sign_bit_set;
        let ends_negative = value == -1 && sign_bit_set;
        if ends_positive || ends_negative {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

/// Reads the WASM binary format from the front of a byte slice. Every read answers `None` at the end of the bytes.
pub(super) struct Cursor<'bytes> {
    bytes: &'bytes [u8],
}

impl<'bytes> Cursor<'bytes> {
    pub(super) fn new(bytes: &'bytes [u8]) -> Self {
        Cursor { bytes }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub(super) fn remaining(&self) -> &'bytes [u8] {
        self.bytes
    }

    pub(super) fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.bytes.split_first()?;
        self.bytes = rest;
        Some(first)
    }

    pub(super) fn take(&mut self, count: usize) -> Option<&'bytes [u8]> {
        let (taken, rest) = self.bytes.split_at_checked(count)?;
        self.bytes = rest;
        Some(taken)
    }

    pub(super) fn unsigned(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    /// An unsigned number that must fit an index or a size of a 32-bit format.
    pub(super) fn index(&mut self) -> Option<u32> {
        u32::try_from(self.unsigned()?).ok()
    }

    /// A length, then that many bytes of UTF-8.
    pub(super) fn string(&mut self) -> Option<&'bytes str> {
        let length = self.index()? as usize;
        std::str::from_utf8(self.take(length)?).ok()
    }
}
