//! The plain layout of `contracts/README.md`: little-endian fixed-width integers, `u32` counts and selectors,
//! fields in order. One value has one encoding, so the reader refuses everything the page says a decoder refuses.

use std::fmt;

/// Why a plain payload was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlainError {
    /// The input ended inside the named field.
    EndsEarly { field: &'static str },
    /// A boolean or option byte other than `0` or `1`.
    BadFlag { field: &'static str, byte: u8 },
    /// A string that is not UTF-8.
    NotUtf8 { field: &'static str },
    /// A selector that names no variant.
    BadSelector { field: &'static str, selector: u32 },
    /// Bytes left over after the value.
    TrailingBytes { count_bytes: usize },
    /// A map whose keys are out of order or repeated, or a sequence the page says is sorted that is not.
    NotSorted { field: &'static str },
    /// A field that is present where the page says it may not be.
    Misplaced { field: &'static str },
    /// An index into a table of the same value that the table does not have.
    OutOfTable { field: &'static str, index: u32 },
}

impl fmt::Display for PlainError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlainError::EndsEarly { field } => write!(out, "input ends inside `{field}`"),
            PlainError::BadFlag { field, byte } => write!(out, "`{field}` has flag byte {byte}, not 0 or 1"),
            PlainError::NotUtf8 { field } => write!(out, "`{field}` is not UTF-8"),
            PlainError::BadSelector { field, selector } => write!(out, "`{field}` has no variant {selector}"),
            PlainError::TrailingBytes { count_bytes } => write!(out, "{count_bytes} bytes left over after the value"),
            PlainError::NotSorted { field } => write!(out, "`{field}` is out of order or repeats a key"),
            PlainError::Misplaced { field } => write!(out, "`{field}` is present where the contract does not allow it"),
            PlainError::OutOfTable { field, index } => write!(out, "`{field}` is {index}, which its table does not have"),
        }
    }
}

impl std::error::Error for PlainError {}

/// Reads one plain value from the front of a byte string.
pub struct Reader<'bytes> {
    rest: &'bytes [u8],
}

impl<'bytes> Reader<'bytes> {
    pub fn new(bytes: &'bytes [u8]) -> Self {
        Reader { rest: bytes }
    }

    fn take(&mut self, count_bytes: usize, field: &'static str) -> Result<&'bytes [u8], PlainError> {
        let (taken, rest) = self.rest.split_at_checked(count_bytes).ok_or(PlainError::EndsEarly { field })?;
        self.rest = rest;
        Ok(taken)
    }

    pub fn u8(&mut self, field: &'static str) -> Result<u8, PlainError> {
        Ok(self.take(1, field)?[0])
    }

    pub fn bool(&mut self, field: &'static str) -> Result<bool, PlainError> {
        match self.u8(field)? {
            0 => Ok(false),
            1 => Ok(true),
            byte => Err(PlainError::BadFlag { field, byte }),
        }
    }

    pub fn u32(&mut self, field: &'static str) -> Result<u32, PlainError> {
        let mut bytes = [0; 4];
        bytes.copy_from_slice(self.take(4, field)?);
        Ok(u32::from_le_bytes(bytes))
    }

    pub fn u64(&mut self, field: &'static str) -> Result<u64, PlainError> {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(self.take(8, field)?);
        Ok(u64::from_le_bytes(bytes))
    }

    pub fn i64(&mut self, field: &'static str) -> Result<i64, PlainError> {
        Ok(self.u64(field)? as i64)
    }

    /// A count, then that many bytes.
    pub fn bytes(&mut self, field: &'static str) -> Result<&'bytes [u8], PlainError> {
        let count_bytes = self.u32(field)? as usize;
        self.take(count_bytes, field)
    }

    /// A count, then that many bytes of UTF-8.
    pub fn string(&mut self, field: &'static str) -> Result<&'bytes str, PlainError> {
        std::str::from_utf8(self.bytes(field)?).map_err(|_| PlainError::NotUtf8 { field })
    }

    /// Whether an option holds a value.
    pub fn option(&mut self, field: &'static str) -> Result<bool, PlainError> {
        self.bool(field)
    }

    /// A count, then that many elements read by `element`.
    pub fn sequence<T>(
        &mut self,
        field: &'static str,
        mut element: impl FnMut(&mut Self) -> Result<T, PlainError>,
    ) -> Result<Vec<T>, PlainError> {
        let count = self.u32(field)? as usize;
        // A count is not trusted for a reservation: each element is at least one byte.
        let mut elements = Vec::with_capacity(count.min(self.rest.len()));
        for _ in 0..count {
            elements.push(element(self)?);
        }
        Ok(elements)
    }

    /// Refuses bytes left over after the value.
    pub fn finish(self) -> Result<(), PlainError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(PlainError::TrailingBytes { count_bytes: self.rest.len() })
        }
    }
}

/// Writes plain values onto the end of a byte string.
#[derive(Default)]
pub struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Writer::default()
    }

    pub fn raw(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    pub fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    pub fn bool(&mut self, value: bool) {
        self.bytes.push(u8::from(value));
    }

    pub fn u32(&mut self, value: u32) {
        self.raw(&value.to_le_bytes());
    }

    pub fn u64(&mut self, value: u64) {
        self.raw(&value.to_le_bytes());
    }

    pub fn i64(&mut self, value: i64) {
        self.raw(&value.to_le_bytes());
    }

    /// A count: the page fixes it at `u32`, so a longer value has no encoding.
    pub fn count(&mut self, count: usize) {
        let count = u32::try_from(count).expect("a plain count fits in u32");
        self.u32(count);
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        self.count(bytes.len());
        self.raw(bytes);
    }

    pub fn string(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}
