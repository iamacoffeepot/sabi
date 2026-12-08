//! A cursor over WebAssembly binary bytes: fixed bytes and LEB128 numbers, each read returning an error that names
//! the offset where the module ended or broke the encoding.

/// Reads a module from its first byte.
pub struct Reader<'bytes> {
    bytes: &'bytes [u8],
    at: usize,
}

impl<'bytes> Reader<'bytes> {
    pub const fn new(bytes: &'bytes [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    pub const fn at(&self) -> usize {
        self.at
    }

    pub const fn is_done(&self) -> bool {
        self.at >= self.bytes.len()
    }

    pub fn byte(&mut self) -> Result<u8, String> {
        let byte = *self.bytes.get(self.at).ok_or_else(|| format!("the module ends at byte {}", self.at))?;
        self.at += 1;
        Ok(byte)
    }

    pub fn take(&mut self, count: usize) -> Result<&'bytes [u8], String> {
        let end = self.at.checked_add(count).filter(|end| *end <= self.bytes.len());
        let end = end.ok_or_else(|| format!("{count} bytes at {} run past the end of the module", self.at))?;
        let taken = &self.bytes[self.at..end];
        self.at = end;
        Ok(taken)
    }

    /// An unsigned LEB128 number of at most 64 bits.
    pub fn unsigned(&mut self) -> Result<u64, String> {
        let start = self.at;
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(format!("the number at byte {start} is longer than 64 bits"))
    }

    pub fn index(&mut self) -> Result<u32, String> {
        let start = self.at;
        u32::try_from(self.unsigned()?).map_err(|_| format!("the index at byte {start} is larger than 32 bits"))
    }

    /// A signed LEB128 number of at most 64 bits, skipped: only its length matters to a reader that copies it.
    pub fn signed(&mut self) -> Result<(), String> {
        let start = self.at;
        for _ in 0..10 {
            if self.byte()? & 0x80 == 0 {
                return Ok(());
            }
        }
        Err(format!("the signed number at byte {start} is longer than 64 bits"))
    }

    pub fn name(&mut self) -> Result<String, String> {
        let length = self.index()?;
        let bytes = self.take(length as usize)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Appends `value` as an unsigned LEB128 number.
pub fn write_unsigned(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let low = u8::try_from(value & 0x7f).unwrap_or(0);
        value >>= 7;
        if value == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

/// Appends `value` as a signed LEB128 number.
pub fn write_signed(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let low = u8::try_from(value & 0x7f).unwrap_or(0);
        value >>= 7;
        let sign_clear = low & 0x40 == 0;
        let ends = (value == 0 && sign_clear) || (value == -1 && !sign_clear);
        if ends {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}
