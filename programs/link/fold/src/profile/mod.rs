//! What ran when the program was last measured: how often each function was entered, which guides step 11's
//! choices (`inline.rs`) and nothing else.
//!
//! The design follows the profile of Anthropic's Rattle compiler (`rattle/compiler/backend/profile`, Apache-2.0): a
//! function is known by a stable key, its count is kept as the number of bits of how often it ran, and the profile
//! reaches only the optimizer's choices. A profile that is stale, partial or of another program therefore costs
//! speed or size and never changes what the module does: a function it does not list is decided as in a link with
//! no profile, and a function it lists that the module does not have is passed over.
//!
//! A profile is one word of lower-case letters, digits and `_`, which is what a setting's value may hold, so that
//! it travels as a setting of the link (`link.profile=<word>`, `switches.rs`) and is part of the options the link's
//! input names: `fuel1_`, then one record of 17 characters for each function of the measured module. A record is
//! the function's key, 16 lower-case hexadecimal digits, then its heat, one digit in base 36. The key is the FNV-1a
//! hash (64 bits) of the function's name in the `name` section. The heat is the number of bits of how many times
//! the function was entered: `0` for a function that never ran, `1` for one entry, `b` for 1,024 to 2,047.
//! `sabi-run profile --link-profile <file>` writes the word from its exact counts, which are the same on every
//! machine.
//!
//! Measure a module linked with `link.inline=off`: a function step 11 took into its callers has no count of its own
//! afterwards, and is then decided as one the profile does not list.

use std::collections::BTreeMap;

/// What begins a profile: the format's name and its version.
const PREFIX: &str = "fuel1_";

/// The characters of one record: the key's 16 hexadecimal digits and the heat's digit.
const RECORD_CHARACTERS: usize = 17;

/// What the profile says of one function, coldest first after the function it does not list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Heat {
    /// Not listed: decided as in a link with no profile.
    Unlisted,
    /// Listed, and never entered.
    Cold,
    /// Entered.
    Ran,
    /// Entered within `inline_hot_span_bits` bits of the function entered most.
    Hot,
}

/// How often each function of a measured module was entered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    /// Each listed function's heat digit, by its key.
    entered_bits: BTreeMap<u64, u8>,
    /// The highest heat digit listed.
    most_entered_bits: u8,
}

impl Profile {
    /// The name a link gives its profile by: the setting `link.profile=<word>`.
    pub const SETTING: &'static str = "profile";

    /// The profile of a link that names none: it lists no function, so it changes nothing.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Reads a profile from its word. The error is the text of a diagnostic: a word that is not a profile must
    /// never leave the link quietly as it was. A function listed twice keeps its higher heat.
    pub fn read(word: &str) -> Result<Self, String> {
        let refused = |why: &str| format!("`link.{}`: {why}", Self::SETTING);
        let records = word
            .strip_prefix(PREFIX)
            .ok_or_else(|| refused(&format!("a profile begins `{PREFIX}` (`sabi-run profile --link-profile`)")))?;
        let (records, []) = records.as_bytes().as_chunks::<RECORD_CHARACTERS>() else {
            return Err(refused("a profile's records are 17 characters each"));
        };
        let mut entered_bits = BTreeMap::new();
        for [key @ .., heat] in records {
            let key = key.iter().try_fold(0u64, |key, digit| Some(key << 4 | u64::from(digit_of(*digit, 16)?)));
            let (Some(key), Some(bits)) = (key, digit_of(*heat, 36)) else {
                return Err(refused("a record is 16 lower-case hexadecimal digits and one digit in base 36"));
            };
            let listed = entered_bits.entry(key).or_insert(bits);
            *listed = bits.max(*listed);
        }
        let most_entered_bits = entered_bits.values().copied().max().unwrap_or_default();
        Ok(Self { entered_bits, most_entered_bits })
    }

    /// The key a function of this name is listed by: the FNV-1a hash, 64 bits, of the name's bytes.
    #[must_use]
    pub fn key(name: &[u8]) -> u64 {
        const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        name.iter().fold(OFFSET_BASIS, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(PRIME))
    }

    /// Whether the profile lists no function.
    #[must_use]
    pub fn is_none(&self) -> bool {
        self.entered_bits.is_empty()
    }

    /// The heat of the function named `name`, where a function is hot that was entered within `hot_span_bits` bits
    /// of the one entered most.
    pub(crate) fn heat(&self, name: &[u8], hot_span_bits: usize) -> Heat {
        let Some(bits) = self.entered_bits.get(&Self::key(name)).copied() else {
            return Heat::Unlisted;
        };
        let hot_from = usize::from(self.most_entered_bits).saturating_sub(hot_span_bits).max(1);
        match bits {
            0 => Heat::Cold,
            bits if usize::from(bits) >= hot_from => Heat::Hot,
            _ => Heat::Ran,
        }
    }
}

/// The value of an ASCII digit of `radix`, lower case alone: one profile has one word.
fn digit_of(digit: u8, radix: u32) -> Option<u8> {
    let lower_case = digit.is_ascii_digit() || digit.is_ascii_lowercase();
    let value = char::from(digit).to_digit(radix).filter(|_| lower_case)?;
    u8::try_from(value).ok()
}

#[cfg(test)]
mod tests;
