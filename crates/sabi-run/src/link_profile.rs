//! A fuel profile as the link program reads it: the word of `-C llvm-args=link.profile=<word>`.
//!
//! The format is the link's to say (`programs/link/fold/src/profile/mod.rs`): `fuel1_`, then for each named function
//! 16 lower-case hexadecimal digits, the FNV-1a hash (64 bits) of its name, and one digit in base 36, the number of
//! bits of how many times it was entered. The counts are exact and the same on every machine, so the same module
//! run on the same arguments and input always gives the same word.

use std::fmt::Write as _;

use crate::measure::Counted;

/// What begins the word: the format's name and its version.
const PREFIX: &str = "fuel1_";

/// The highest heat a digit in base 36 holds.
const MOST_BITS: u32 = 35;

/// The word for `functions`, in the order given. A function the name section does not name has no record: the
/// link knows a function by its name.
#[must_use]
pub fn link_profile(functions: &[Counted]) -> String {
    let mut word = PREFIX.to_owned();
    for counted in functions.iter().filter(|counted| !counted.function.name.is_empty()) {
        let bits = counted.calls.bit_width().min(MOST_BITS);
        let heat = char::from_digit(bits, MOST_BITS + 1).unwrap_or('z');
        let _ = write!(word, "{:016x}{heat}", key(counted.function.name.as_bytes()));
    }
    word
}

/// The key the link lists a function of this name by.
fn key(name: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    name.iter().fold(OFFSET_BASIS, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(PRIME))
}

#[cfg(test)]
mod tests {
    use super::{key, link_profile};
    use crate::measure::Counted;
    use crate::profile::Function;

    fn counted(name: &str, calls: u64) -> Counted {
        let function = Function { index: 0, name: name.to_owned(), body_bytes: 0, operators: 0 };
        Counted { function, fuel: 0, calls, watched_calls: 0 }
    }

    /// Catches a key or a heat that is not the one the link reads (its `profile.rs` holds the same key vector): the
    /// link would then find no function listed, or find every function colder or hotter than it ran.
    #[test]
    fn the_word_holds_each_named_function_by_the_links_key_and_bits() {
        assert_eq!(key(b"dlmalloc"), 0x2525_89f2_8514_28d5);

        let functions = [counted("dlmalloc", 1_024), counted("", 7), counted("never", 0), counted("all", u64::MAX)];
        let never = key(b"never");
        let all = key(b"all");
        assert_eq!(link_profile(&functions), format!("fuel1_252589f2851428d5b{never:016x}0{all:016x}z"));
    }
}
