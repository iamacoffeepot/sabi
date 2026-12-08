//! The plain layout: a value written by its shape alone (Aethereal's ADR-0002, unchanged).
//!
//! Integers are fixed width and little-endian, a count or a selector is a `u32`, a struct is its fields in order, and
//! a map is its pairs in ascending key order. One value has one encoding.

use crate::reference::{ErasedRef, Tag};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::error::Error;
use core::fmt;

/// Why bytes were refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// The input ended before the value did.
    Ended,
    /// Bytes were left over after the value.
    Leftover,
    /// A boolean or option byte other than 0 or 1.
    Flag(u8),
    /// A string that is not UTF-8.
    Utf8,
    /// A selector that names no variant of the enum.
    Selector {
        /// The enum.
        of: &'static str,
        /// The selector read.
        selector: u32,
    },
    /// A map whose keys are out of order or repeated.
    MapOrder,
    /// A reference, or an artifact, of another kind than the one stated.
    WrongKind {
        /// The tag the field or caller states.
        expected: Tag,
        /// The tag read.
        found: Tag,
    },
    /// A value the kind's own rules refuse, and which rule.
    Invalid(&'static str),
    /// An artifact whose tag is no kind of these contracts: it was written under other contracts.
    UnknownKind(Tag),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ended => out.write_str("the input ended before the value did"),
            Self::Leftover => out.write_str("bytes were left over after the value"),
            Self::Flag(byte) => write!(out, "a boolean or option byte of {byte}"),
            Self::Utf8 => out.write_str("a string that is not UTF-8"),
            Self::Selector { of, selector } => write!(out, "selector {selector} names no variant of {of}"),
            Self::MapOrder => out.write_str("a map whose keys are out of order or repeated"),
            Self::WrongKind { expected, found } => write!(out, "kind tag {found} where {expected} was stated"),
            Self::Invalid(rule) => write!(out, "refused: {rule}"),
            Self::UnknownKind(tag) => write!(
                out,
                "kind tag {tag} is no kind of these contracts: the artifact was written under other contracts, so \
                 read it with the runner of the set that wrote it, or write the input again"
            ),
        }
    }
}

impl Error for DecodeError {}

/// Bytes being read as plain data.
pub struct Reader<'a> {
    input: &'a [u8],
}

impl<'a> Reader<'a> {
    /// A reader at the start of `input`.
    #[must_use]
    pub fn new(input: &'a [u8]) -> Self {
        Self { input }
    }

    /// The next `count` bytes.
    ///
    /// # Errors
    ///
    /// [`DecodeError::Ended`] when fewer remain.
    pub fn take(&mut self, count: usize) -> Result<&'a [u8], DecodeError> {
        let (taken, rest) = self.input.split_at_checked(count).ok_or(DecodeError::Ended)?;
        self.input = rest;
        Ok(taken)
    }

    /// The next `N` bytes as an array.
    ///
    /// # Errors
    ///
    /// [`DecodeError::Ended`] when fewer remain.
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut out = [0_u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    /// A count: how many elements or bytes follow.
    ///
    /// # Errors
    ///
    /// [`DecodeError::Ended`] when the input ends first.
    pub fn count(&mut self) -> Result<usize, DecodeError> {
        // A `u32` fits a `usize` on every target this crate builds for (32 bits and up).
        Ok(u32::read(self)? as usize)
    }

    /// How many bytes remain. A count read from the input is never trusted past this.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.input.len()
    }

    /// Ends the read.
    ///
    /// # Errors
    ///
    /// [`DecodeError::Leftover`] when bytes remain.
    pub fn finish(self) -> Result<(), DecodeError> {
        if self.input.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::Leftover)
        }
    }
}

/// A value with a plain layout.
pub trait Plain: Sized {
    /// Appends the value's bytes.
    fn write(&self, out: &mut Vec<u8>);

    /// Reads one value from the front of `input`.
    ///
    /// # Errors
    ///
    /// [`DecodeError`] when the bytes are not a value of this shape.
    fn read(input: &mut Reader<'_>) -> Result<Self, DecodeError>;

    /// Appends every reference the value holds, in the order they are written.
    fn cite(&self, _out: &mut Vec<ErasedRef>) {}

    /// Appends the shape as text: what `contracts/shapes.txt` records, so that a layout cannot change under a name.
    fn shape(out: &mut String);
}

/// The plain bytes of `value`.
#[must_use]
pub fn to_plain<T: Plain>(value: &T) -> Vec<u8> {
    let mut out = Vec::new();
    value.write(&mut out);
    out
}

/// The value that `bytes` are, all of them.
///
/// # Errors
///
/// [`DecodeError`] when the bytes are not exactly one value of this shape.
pub fn from_plain<T: Plain>(bytes: &[u8]) -> Result<T, DecodeError> {
    let mut reader = Reader::new(bytes);
    let value = T::read(&mut reader)?;
    reader.finish()?;
    Ok(value)
}

/// Writes a count.
///
/// # Panics
///
/// When `count` does not fit a `u32`: such a value has no plain layout.
pub fn write_count(count: usize, out: &mut Vec<u8>) {
    u32::try_from(count).expect("a count fits 32 bits").write(out);
}

impl Plain for bool {
    fn write(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match u8::read(input)? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(DecodeError::Flag(other)),
        }
    }

    fn shape(out: &mut String) {
        out.push_str("bool");
    }
}

macro_rules! plain_integer {
    ($($integer:ty),*) => {$(
        impl Plain for $integer {
            fn write(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }

            fn read(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
                Ok(Self::from_le_bytes(input.array()?))
            }

            fn shape(out: &mut String) {
                out.push_str(stringify!($integer));
            }
        }
    )*};
}

plain_integer!(u8, u16, u32, u64, i64);

impl Plain for String {
    fn write(&self, out: &mut Vec<u8>) {
        write_count(self.len(), out);
        out.extend_from_slice(self.as_bytes());
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let count = input.count()?;
        let bytes = input.take(count)?;
        Self::from_utf8(bytes.to_vec()).map_err(|_| DecodeError::Utf8)
    }

    fn shape(out: &mut String) {
        out.push_str("string");
    }
}

impl<T: Plain> Plain for Vec<T> {
    fn write(&self, out: &mut Vec<u8>) {
        write_count(self.len(), out);
        for element in self {
            element.write(out);
        }
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let count = input.count()?;

        // The count came from the input, so it reserves no more than the input could hold.
        let mut out = Self::with_capacity(count.min(input.remaining()));
        for _ in 0..count {
            out.push(T::read(input)?);
        }
        Ok(out)
    }

    fn cite(&self, out: &mut Vec<ErasedRef>) {
        for element in self {
            element.cite(out);
        }
    }

    fn shape(out: &mut String) {
        out.push_str("seq(");
        T::shape(out);
        out.push(')');
    }
}

impl<T: Plain> Plain for Option<T> {
    fn write(&self, out: &mut Vec<u8>) {
        match self {
            None => out.push(0),
            Some(value) => {
                out.push(1);
                value.write(out);
            }
        }
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match u8::read(input)? {
            0 => Ok(None),
            1 => Ok(Some(T::read(input)?)),
            other => Err(DecodeError::Flag(other)),
        }
    }

    fn cite(&self, out: &mut Vec<ErasedRef>) {
        if let Some(value) = self {
            value.cite(out);
        }
    }

    fn shape(out: &mut String) {
        out.push_str("option(");
        T::shape(out);
        out.push(')');
    }
}

impl<V: Plain> Plain for BTreeMap<String, V> {
    fn write(&self, out: &mut Vec<u8>) {
        // A `BTreeMap<String, _>` iterates in ascending order of the keys' UTF-8 bytes, which is the layout's order.
        write_count(self.len(), out);
        for (key, value) in self {
            key.write(out);
            value.write(out);
        }
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let count = input.count()?;
        let mut out = Self::new();
        for _ in 0..count {
            let key = String::read(input)?;
            let value = V::read(input)?;

            let ascends = out.last_key_value().is_none_or(|(last, _)| last.as_bytes() < key.as_bytes());
            if !ascends {
                return Err(DecodeError::MapOrder);
            }
            out.insert(key, value);
        }
        Ok(out)
    }

    fn cite(&self, out: &mut Vec<ErasedRef>) {
        for value in self.values() {
            value.cite(out);
        }
    }

    fn shape(out: &mut String) {
        out.push_str("map(string,");
        V::shape(out);
        out.push(')');
    }
}

/// A struct with a plain layout: its fields in the order written here.
macro_rules! plain_struct {
    (
        $(#[$meta:meta])*
        pub struct $name:ident {
            $($(#[$field_meta:meta])* pub $field:ident: $shape:ty,)*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $name {
            $($(#[$field_meta])* pub $field: $shape,)*
        }

        impl $crate::plain::Plain for $name {
            fn write(&self, out: &mut alloc::vec::Vec<u8>) {
                $($crate::plain::Plain::write(&self.$field, out);)*
            }

            fn read(input: &mut $crate::plain::Reader<'_>) -> Result<Self, $crate::plain::DecodeError> {
                Ok(Self { $($field: <$shape as $crate::plain::Plain>::read(input)?,)* })
            }

            fn cite(&self, out: &mut alloc::vec::Vec<$crate::reference::ErasedRef>) {
                $($crate::plain::Plain::cite(&self.$field, out);)*
            }

            fn shape(out: &mut alloc::string::String) {
                out.push_str(concat!(stringify!($name), "{"));
                $(
                    out.push_str(concat!(stringify!($field), ":"));
                    <$shape as $crate::plain::Plain>::shape(out);
                    out.push(',');
                )*
                out.push('}');
            }
        }
    };
}

/// An enum with a plain layout: a selector, then the selected variant's fields in the order written here.
macro_rules! plain_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident = $selector:literal {
                $($(#[$field_meta:meta])* $field:ident: $shape:ty,)*
            },)*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum $name {
            $($(#[$variant_meta])* $variant {
                $($(#[$field_meta])* $field: $shape,)*
            },)*
        }

        impl $crate::plain::Plain for $name {
            fn write(&self, out: &mut alloc::vec::Vec<u8>) {
                match self {
                    $(Self::$variant { $($field,)* } => {
                        $crate::plain::Plain::write(&($selector as u32), out);
                        $($crate::plain::Plain::write($field, out);)*
                    })*
                }
            }

            fn read(input: &mut $crate::plain::Reader<'_>) -> Result<Self, $crate::plain::DecodeError> {
                match <u32 as $crate::plain::Plain>::read(input)? {
                    $($selector => Ok(Self::$variant { $($field: <$shape as $crate::plain::Plain>::read(input)?,)* }),)*
                    selector => Err($crate::plain::DecodeError::Selector { of: stringify!($name), selector }),
                }
            }

            fn cite(&self, _out: &mut alloc::vec::Vec<$crate::reference::ErasedRef>) {
                match self {
                    $(Self::$variant { $($field,)* } => {
                        $($crate::plain::Plain::cite($field, _out);)*
                    })*
                }
            }

            fn shape(out: &mut alloc::string::String) {
                out.push_str(concat!(stringify!($name), "["));
                $(
                    out.push_str(concat!(stringify!($variant), "=", stringify!($selector), "{"));
                    $(
                        out.push_str(concat!(stringify!($field), ":"));
                        <$shape as $crate::plain::Plain>::shape(out);
                        out.push(',');
                    )*
                    out.push_str("},");
                )*
                out.push(']');
            }
        }
    };
}

/// An enum whose variants hold nothing: its layout is the selector alone.
macro_rules! plain_choice {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident = $selector:literal,)*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant,)*
        }

        impl $crate::plain::Plain for $name {
            fn write(&self, out: &mut alloc::vec::Vec<u8>) {
                let selector: u32 = match self {
                    $(Self::$variant => $selector,)*
                };
                $crate::plain::Plain::write(&selector, out);
            }

            fn read(input: &mut $crate::plain::Reader<'_>) -> Result<Self, $crate::plain::DecodeError> {
                match <u32 as $crate::plain::Plain>::read(input)? {
                    $($selector => Ok(Self::$variant),)*
                    selector => Err($crate::plain::DecodeError::Selector { of: stringify!($name), selector }),
                }
            }

            fn shape(out: &mut alloc::string::String) {
                out.push_str(concat!(stringify!($name), "["));
                $(out.push_str(concat!(stringify!($variant), "=", stringify!($selector), ","));)*
                out.push(']');
            }
        }
    };
}

pub(crate) use {plain_choice, plain_enum, plain_struct};
