//! Framing: an artifact's bytes are its kind's tag, then its payload.

use crate::kinds::analyse::{AnalyseInput, AnalyseResult};
use crate::kinds::emit::EmitResult;
use crate::kinds::leaf::{Blob, CheckedBodies, CrateMetadata, Module, Object};
use crate::kinds::library::LibrarySet;
use crate::kinds::link::{LinkInput, LinkLibraries, LinkResult};
use crate::kinds::options::Options;
use crate::kinds::source::{Diagnostics, SourceTree};
use crate::kinds::task::{
    Bodies, BodiesTask, CheckBodiesTask, CheckGroupTask, CompareCheckedTask, ComparedChecked, CrateSize, LowerUnitTask,
    LoweredUnits, OptimiseGroupTask, Units,
};
use crate::kinds::tokens::{TokensReply, TokensRequest};
use crate::kinds::unit::UnitIr;
use crate::plain::DecodeError;
use crate::reference::{ErasedRef, Ref, TAG_BYTES, Tag};
use alloc::string::String;
use alloc::vec::Vec;
use wasm_rustc_digest::Digest;

/// An artifact kind: a name, and a payload layout.
pub trait Kind: Sized {
    /// The kind's name, version included.
    const NAME: &'static str;

    /// The eight bytes that begin every artifact of the kind.
    const TAG: Tag = Tag::of_name(Self::NAME);

    /// Appends the payload.
    fn write_payload(&self, out: &mut Vec<u8>);

    /// The value a payload is.
    ///
    /// # Errors
    ///
    /// [`DecodeError`] when the payload is not one of this kind.
    fn read_payload(payload: &[u8]) -> Result<Self, DecodeError>;

    /// Appends every reference the value holds.
    fn cite(&self, out: &mut Vec<ErasedRef>);

    /// The payload's layout as text, with the name of every kind it refers to. `contracts/shapes.txt` records it
    /// beside the name, and a test refuses a shape that differs from the one recorded: a kind never changes.
    fn shape() -> String;

    /// The rules of the kind that its layout alone does not state: sorted sequences, indexes in range.
    ///
    /// # Errors
    ///
    /// [`DecodeError::Invalid`] naming the rule broken.
    fn check(&self) -> Result<(), DecodeError> {
        Ok(())
    }
}

/// The framed bytes of `value`: what is stored, digested, and handed to a program.
///
/// # Errors
///
/// [`DecodeError::Invalid`] when the value breaks a rule of its kind, so that no artifact is written that a reader
/// would refuse.
pub fn frame<K: Kind>(value: &K) -> Result<Vec<u8>, DecodeError> {
    value.check()?;
    let mut out = Vec::from(K::TAG.bytes());
    value.write_payload(&mut out);
    Ok(out)
}

/// The tag that framed bytes begin with.
///
/// # Errors
///
/// [`DecodeError::Ended`] when there are fewer than eight bytes.
pub fn tag_of(framed: &[u8]) -> Result<Tag, DecodeError> {
    let tag = framed.first_chunk::<TAG_BYTES>().ok_or(DecodeError::Ended)?;
    Ok(Tag::from_bytes(*tag))
}

/// The value of kind `K` that framed bytes are.
///
/// # Errors
///
/// [`DecodeError`] when the bytes are of another kind, are not a payload of this kind, or break one of its rules.
pub fn unframe<K: Kind>(framed: &[u8]) -> Result<K, DecodeError> {
    let found = tag_of(framed)?;
    if found != K::TAG {
        return Err(DecodeError::WrongKind { expected: K::TAG, found });
    }

    let value = K::read_payload(&framed[TAG_BYTES..])?;
    value.check()?;
    Ok(value)
}

/// A reference to the artifact of kind `K` whose framed bytes these are.
#[must_use]
pub fn reference<K: Kind>(framed: &[u8]) -> Ref<K> {
    Ref::new(Digest::of(framed))
}

/// One kind these contracts list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindRow {
    /// The kind's name, version included.
    pub name: &'static str,
    /// The tag that follows from the name.
    pub tag: Tag,
    /// The payload's layout as text.
    pub shape: String,
}

macro_rules! known_kinds {
    ($($kind:ty,)*) => {
        /// The name of the kind with this tag: none for a kind these contracts do not list.
        #[must_use]
        pub fn kind_name(tag: Tag) -> Option<&'static str> {
            $(if tag == <$kind>::TAG {
                return Some(<$kind>::NAME);
            })*
            None
        }

        /// Every kind these contracts list, in the order of `contracts/README.md`.
        #[must_use]
        pub fn kinds() -> Vec<KindRow> {
            alloc::vec![$(KindRow { name: <$kind>::NAME, tag: <$kind>::TAG, shape: <$kind>::shape() },)*]
        }

        /// Every reference in an artifact's payload, in the order written.
        ///
        /// # Errors
        ///
        /// [`DecodeError`] when the bytes are not a valid artifact of the kind their tag names, and
        /// [`DecodeError::UnknownKind`] or [`DecodeError::Superseded`] when the tag is no kind of these contracts:
        /// such an artifact cannot be walked, and to treat it as a leaf would cut a closure short without a word.
        pub fn citations(framed: &[u8]) -> Result<Vec<ErasedRef>, DecodeError> {
            let tag = tag_of(framed)?;
            let mut out = Vec::new();
            $(if tag == <$kind>::TAG {
                unframe::<$kind>(framed)?.cite(&mut out);
                return Ok(out);
            })*
            Err(DecodeError::UnknownKind(tag))
        }
    };
}

known_kinds!(
    Blob,
    SourceTree,
    LibrarySet,
    Options,
    Diagnostics,
    CrateMetadata,
    UnitIr,
    Object,
    Module,
    TokensRequest,
    TokensReply,
    AnalyseInput,
    AnalyseResult,
    BodiesTask,
    Bodies,
    Units,
    LowerUnitTask,
    LoweredUnits,
    CheckBodiesTask,
    CheckedBodies,
    CompareCheckedTask,
    ComparedChecked,
    CrateSize,
    CheckGroupTask,
    OptimiseGroupTask,
    EmitResult,
    LinkLibraries,
    LinkInput,
    LinkResult,
);

/// A kind whose payload is one plain value.
macro_rules! plain_kind {
    ($kind:ty, $name:literal) => {
        plain_kind!($kind, $name, |_value| Ok(()));
    };
    ($kind:ty, $name:literal, $check:expr) => {
        impl $crate::artifact::Kind for $kind {
            const NAME: &'static str = $name;

            fn write_payload(&self, out: &mut alloc::vec::Vec<u8>) {
                $crate::plain::Plain::write(self, out);
            }

            fn read_payload(payload: &[u8]) -> Result<Self, $crate::plain::DecodeError> {
                $crate::plain::from_plain(payload)
            }

            fn cite(&self, out: &mut alloc::vec::Vec<$crate::reference::ErasedRef>) {
                $crate::plain::Plain::cite(self, out);
            }

            fn shape() -> alloc::string::String {
                let mut out = alloc::string::String::new();
                <Self as $crate::plain::Plain>::shape(&mut out);
                out
            }

            fn check(&self) -> Result<(), $crate::plain::DecodeError> {
                let check: fn(&Self) -> Result<(), $crate::plain::DecodeError> = $check;
                check(self)
            }
        }
    };
}

pub(crate) use plain_kind;
