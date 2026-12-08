//! The kinds, grouped by the program that reads or writes them.

pub mod analyse;
pub mod emit;
pub mod leaf;
pub mod library;
pub mod link;
pub mod options;
pub mod source;
pub mod task;
pub mod tokens;
pub mod unit;

use crate::plain::DecodeError;

/// Whether each of `items` is `before` the one after it, as a sequence the contract calls sorted must be.
pub fn ascends<T>(items: &[T], before: impl Fn(&T, &T) -> bool) -> bool {
    items.windows(2).all(|pair| before(&pair[0], &pair[1]))
}

/// Refuses with `rule` unless `holds`.
pub fn require(holds: bool, rule: &'static str) -> Result<(), DecodeError> {
    if holds {
        Ok(())
    } else {
        Err(DecodeError::Invalid(rule))
    }
}
