//! The program's linear memory, as the calls read and write it. A pointer or length that leaves the memory is the
//! program's error (`FAULT`), never the fault of whoever answers the call.

use crate::errno::{Errno, Outcome};
use std::ops::Range;

/// The program's memory for the length of one call. Whoever answers the calls says how a range of it is reached:
/// a slice of the instance's memory from outside ([`SliceMemory`]), or the module's own addresses from inside.
pub trait Memory {
    /// The `len_bytes` bytes at `pointer`.
    ///
    /// # Errors
    ///
    /// `FAULT` when the range leaves the memory.
    fn bytes(&self, pointer: u32, len_bytes: u32) -> Result<&[u8], Errno>;

    /// The `len_bytes` bytes at `pointer`, to write.
    ///
    /// # Errors
    ///
    /// `FAULT` when the range leaves the memory.
    fn bytes_mut(&mut self, pointer: u32, len_bytes: u32) -> Result<&mut [u8], Errno>;

    /// A path or name the program passed: its bytes must be UTF-8.
    fn text(&self, pointer: u32, len_bytes: u32) -> Result<&str, Errno> {
        str::from_utf8(self.bytes(pointer, len_bytes)?).map_err(|_| Errno::ILSEQ)
    }

    fn write(&mut self, pointer: u32, bytes: &[u8]) -> Outcome {
        let len_bytes = u32::try_from(bytes.len()).map_err(|_| Errno::FAULT)?;
        self.bytes_mut(pointer, len_bytes)?.copy_from_slice(bytes);
        Ok(())
    }

    fn write_u8(&mut self, pointer: u32, value: u8) -> Outcome {
        self.write(pointer, &[value])
    }

    fn write_u16(&mut self, pointer: u32, value: u16) -> Outcome {
        self.write(pointer, &value.to_le_bytes())
    }

    fn write_u32(&mut self, pointer: u32, value: u32) -> Outcome {
        self.write(pointer, &value.to_le_bytes())
    }

    fn write_u64(&mut self, pointer: u32, value: u64) -> Outcome {
        self.write(pointer, &value.to_le_bytes())
    }

    fn read_u8(&self, pointer: u32) -> Result<u8, Errno> {
        Ok(self.bytes(pointer, 1)?[0])
    }

    fn read_u32(&self, pointer: u32) -> Result<u32, Errno> {
        let mut value = [0; 4];
        value.copy_from_slice(self.bytes(pointer, 4)?);
        Ok(u32::from_le_bytes(value))
    }

    fn read_u64(&self, pointer: u32) -> Result<u64, Errno> {
        let mut value = [0; 8];
        value.copy_from_slice(self.bytes(pointer, 8)?);
        Ok(u64::from_le_bytes(value))
    }

    /// The buffers of a scatter or gather list: each a pointer and a length.
    fn vectors(&self, list: u32, count: u32) -> Result<Vec<(u32, u32)>, Errno> {
        let mut vectors = Vec::new();
        for index in 0..count {
            let entry = index.checked_mul(8).and_then(|offset| list.checked_add(offset)).ok_or(Errno::FAULT)?;
            vectors.push((self.read_u32(entry)?, self.read_u32(entry.checked_add(4).ok_or(Errno::FAULT)?)?));
        }
        Ok(vectors)
    }
}

/// A program's memory seen from outside the instance: the whole of it as one slice.
pub struct SliceMemory<'a> {
    memory: &'a mut [u8],
}

impl<'a> SliceMemory<'a> {
    /// The memory `memory` is, for one call.
    pub fn new(memory: &'a mut [u8]) -> Self {
        Self { memory }
    }

    fn range(&self, pointer: u32, len_bytes: u32) -> Result<Range<usize>, Errno> {
        let start = pointer as usize;
        let end = start.checked_add(len_bytes as usize).ok_or(Errno::FAULT)?;
        if end > self.memory.len() {
            return Err(Errno::FAULT);
        }
        Ok(start..end)
    }
}

impl Memory for SliceMemory<'_> {
    fn bytes(&self, pointer: u32, len_bytes: u32) -> Result<&[u8], Errno> {
        Ok(&self.memory[self.range(pointer, len_bytes)?])
    }

    fn bytes_mut(&mut self, pointer: u32, len_bytes: u32) -> Result<&mut [u8], Errno> {
        let range = self.range(pointer, len_bytes)?;
        Ok(&mut self.memory[range])
    }
}
