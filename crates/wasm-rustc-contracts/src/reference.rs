//! Kind tags and references: how one artifact names another.

use crate::artifact;
use crate::artifact::Kind;
use crate::plain::{DecodeError, Plain, Reader};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::marker::PhantomData;
use wasm_rustc_digest::Digest;

/// The number of bytes in a kind tag.
pub const TAG_BYTES: usize = 8;

/// A kind's tag: the 64-bit FNV-1a hash of its name, the eight bytes that begin every artifact of the kind.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tag(u64);

impl Tag {
    /// The tag of the kind named `name`.
    #[must_use]
    pub const fn of_name(name: &str) -> Self {
        let bytes = name.as_bytes();
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut index = 0;
        while index < bytes.len() {
            hash ^= bytes[index] as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            index += 1;
        }
        Self(hash)
    }

    /// The tag as the eight bytes written: little-endian.
    #[must_use]
    pub const fn bytes(self) -> [u8; TAG_BYTES] {
        self.0.to_le_bytes()
    }

    /// The tag those eight bytes are.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; TAG_BYTES]) -> Self {
        Self(u64::from_le_bytes(bytes))
    }
}

impl fmt::Display for Tag {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = artifact::kind_name(*self);
        match name {
            Some(name) => out.write_str(name),
            None => write!(out, "0x{:016x}", self.0),
        }
    }
}

impl fmt::Debug for Tag {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Tag({self})")
    }
}

/// A reference to an artifact of any kind: its tag, then its digest, 40 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ErasedRef {
    /// The kind of the artifact referred to.
    pub tag: Tag,
    /// The digest of its framed bytes.
    pub digest: Digest,
}

impl fmt::Display for ErasedRef {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}:{}", self.tag, self.digest)
    }
}

/// A reference to an artifact of kind `K`. It has the bytes of an [`ErasedRef`]; its decode refuses another tag.
pub struct Ref<K> {
    digest: Digest,
    kind: PhantomData<fn() -> K>,
}

impl<K: Kind> Ref<K> {
    /// A reference to the artifact of kind `K` whose framed bytes have this digest.
    #[must_use]
    pub const fn new(digest: Digest) -> Self {
        Self { digest, kind: PhantomData }
    }

    /// The digest of the artifact referred to.
    #[must_use]
    pub const fn digest(&self) -> Digest {
        self.digest
    }

    /// The reference without its type.
    #[must_use]
    pub const fn erase(&self) -> ErasedRef {
        ErasedRef { tag: K::TAG, digest: self.digest }
    }
}

impl<K> Clone for Ref<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K> Copy for Ref<K> {}

impl<K> PartialEq for Ref<K> {
    fn eq(&self, other: &Self) -> bool {
        self.digest == other.digest
    }
}

impl<K> Eq for Ref<K> {}

impl<K: Kind> fmt::Debug for Ref<K> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Ref({})", self.erase())
    }
}

impl<K: Kind> Plain for Ref<K> {
    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&K::TAG.bytes());
        out.extend_from_slice(self.digest.bytes());
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let found = Tag::from_bytes(input.array()?);
        if found != K::TAG {
            return Err(DecodeError::WrongKind { expected: K::TAG, found });
        }
        Ok(Self::new(Digest::from_bytes(input.array()?)))
    }

    fn cite(&self, out: &mut Vec<ErasedRef>) {
        out.push(self.erase());
    }

    // The name of the kind referred to, so that a kind's shape changes when a kind it refers to is renamed.
    fn shape(out: &mut String) {
        out.push_str("ref(");
        out.push_str(K::NAME);
        out.push(')');
    }
}
