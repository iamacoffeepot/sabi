//! The digest that names an artifact: BLAKE3 in its default mode, 32 bytes.
//!
//! Written from the BLAKE3 specification (the tree of 1024-byte chunks over the BLAKE2s-derived compression
//! function), with no dependencies, so that a `wasm32-wasip1` program and the native harness share one small crate.
//! It is checked against the official test vectors in `tests`.
//!
//! On wasm32 with simd128 (the programs are built with it), `Hasher::update` compresses four whole chunks at once, one
//! chunk per vector lane (`blake3::simd`); the arithmetic and the digest are the scalar ones.

#![no_std]
#![forbid(unsafe_code)]

mod blake3;
mod hex;

use core::fmt;
use core::str::from_utf8;

pub use blake3::Hasher;

/// The number of bytes in a digest.
pub const DIGEST_BYTES: usize = 32;

/// The BLAKE3 digest of an artifact's framed bytes.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Digest([u8; DIGEST_BYTES]);

impl Digest {
    /// The digest of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        let mut hasher = Hasher::new();
        hasher.update(bytes);
        hasher.finish()
    }

    /// A digest from its 32 bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; DIGEST_BYTES]) -> Self {
        Self(bytes)
    }

    /// The digest's 32 bytes.
    #[must_use]
    pub const fn bytes(&self) -> &[u8; DIGEST_BYTES] {
        &self.0
    }

    /// A digest from 64 lowercase hex digits: none for any other text.
    #[must_use]
    pub fn from_hex(text: &str) -> Option<Self> {
        hex::decode(text).map(Self)
    }

    /// The digest as 64 lowercase hex digits.
    #[must_use]
    pub fn hex(&self) -> [u8; DIGEST_BYTES * 2] {
        hex::encode(&self.0)
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.hex();
        // The digits are ASCII by construction.
        out.write_str(from_utf8(&digits).unwrap_or(""))
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Digest({self})")
    }
}

#[cfg(test)]
mod tests;
