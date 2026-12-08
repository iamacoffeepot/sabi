//! Settings of the emit and link programs, given as words of `-C llvm-args`.
//!
//! `-C llvm-args` is where rustc takes a code generator's own options, and upstream's Cranelift backend reads its one
//! option there (`jit-mode`). A word that begins `emit.` or `link.` is a setting of that program, written
//! `<program>.<name>=<value>`:
//!
//! - an `emit.` word is written into the flags of every unit of the crate, under its whole name, so that a unit
//!   carries what the emit program is to do with it. What a name means is the emit program's to say: it refuses a
//!   unit that names a setting it does not have, so nothing here lists the names, and a new one needs no change to
//!   this program;
//! - a `link.` word stays where it is: the link program is given the crate's options and reads the word there;
//! - an `analyse.` word is a setting of this program's own driver, read here: `analyse.copy_size=<n>`, the largest
//!   function (MIR statements and terminators) copied into every unit that calls it (`driver/src/copies.rs`), 25
//!   when no word gives it, 0 for rustc's own rule alone; and `analyse.copy_branching_size=<n>`, the largest
//!   generic function copied the same way when a parameter of its decides a branch in it, 0 (none) when no word
//!   gives it.
//!   A name this program does not have is refused.
//!
//! Every other word is upstream's, read by its own parser as before.
//!
//! The words are part of the crate's options, which every program's input holds or is made from, so no result is
//! remembered across two settings. A crate that gives none has the units it had before the words existed, but for
//! the copies `analyse.copy_size`'s default makes; `analyse.copy_size=0` takes those away as well.

use std::collections::BTreeMap;

/// What begins a word that is a setting of the emit program, and the name of that setting among a unit's flags.
const EMIT_PREFIX: &str = "emit.";

/// What begins a word that is a setting of the link program.
const LINK_PREFIX: &str = "link.";

/// What begins a word that is a setting of this program's own driver.
const ANALYSE_PREFIX: &str = "analyse.";

/// A setting of this program's own driver: the largest function copied into every unit that calls it.
const COPY_SIZE: &str = "analyse.copy_size";

/// A setting of this program's own driver: the largest generic function copied into every unit that calls it when one
/// of its parameters decides a branch in it, so that a call passing a constant there can fold the branch once taken in.
const COPY_BRANCHING_SIZE: &str = "analyse.copy_branching_size";

/// `analyse.copy_size` when no word gives it: of the sizes measured, the one that makes the code fastest and
/// smallest while the build costs what it did without copies.
pub const DEFAULT_COPY_SIZE: usize = 25;

/// `analyse.copy_branching_size` when no word gives it: none. At 200 it takes 5.0 / 2.4 / 3.8% off the workloads'
/// instructions for a whole build ~8.6% longer; off by default as an opt-in setting.
pub const DEFAULT_COPY_BRANCHING_SIZE: usize = 0;

/// The words of `-C llvm-args`, told apart.
#[derive(Debug, PartialEq, Eq)]
pub struct BackendWords {
    /// The emit program's settings by whole name (`emit.<name>`), as every unit's flags carry them.
    pub emit: BTreeMap<String, String>,
    /// The words that are upstream's backend's, in the order given.
    pub upstream: Vec<String>,
    /// `analyse.copy_size`: functions whose optimised MIR has at most this many statements and terminators are
    /// copied into every unit that calls them; 0 leaves the copying to rustc's own rule.
    pub copy_size: usize,
    /// `analyse.copy_branching_size`: generic functions of at most this size are copied the same way when a parameter
    /// decides a branch in them; 0 copies none by this rule.
    pub copy_branching_size: usize,
}

/// Tells the words apart. The error is the text of a diagnostic: a word of a program's that is not
/// `<program>.<name>=<value>`, an emit or analyse setting given twice, or an analyse setting this program does not
/// have or a size that is not a number.
pub fn read(words: &[String]) -> Result<BackendWords, String> {
    let mut emit = BTreeMap::new();
    let mut upstream = Vec::new();
    let mut analyse = BTreeMap::new();
    for word in words {
        let of_emit = word.starts_with(EMIT_PREFIX);
        let of_link = word.starts_with(LINK_PREFIX);
        let of_analyse = word.starts_with(ANALYSE_PREFIX);
        let a_setting = of_emit || of_link || of_analyse;
        if !a_setting {
            upstream.push(word.clone());
            continue;
        }
        let (name, value) = setting(word)?;
        if of_analyse {
            let size = read_size(word, name, value)?;
            let given_before = analyse.insert(name, size).is_some();
            if given_before {
                return Err(format!("`-C llvm-args={word}`: the setting `{name}` is given twice"));
            }
            continue;
        }
        if !of_emit {
            continue;
        }
        let given_before = emit.insert(name.to_owned(), value.to_owned()).is_some();
        if given_before {
            return Err(format!("`-C llvm-args={word}`: the setting `{name}` is given twice"));
        }
    }
    let copy_size = analyse.get(COPY_SIZE).copied().unwrap_or(DEFAULT_COPY_SIZE);
    let copy_branching_size = analyse.get(COPY_BRANCHING_SIZE).copied().unwrap_or(DEFAULT_COPY_BRANCHING_SIZE);
    Ok(BackendWords { emit, upstream, copy_size, copy_branching_size })
}

/// The size an `analyse.` word gives, which must name one of this program's settings and be a number.
fn read_size(word: &str, name: &str, value: &str) -> Result<usize, String> {
    let known = name == COPY_SIZE || name == COPY_BRANCHING_SIZE;
    if !known {
        return Err(format!(
            "`-C llvm-args={word}`: the analyse program has no setting `{name}`; it has `{COPY_SIZE}` and \
             `{COPY_BRANCHING_SIZE}`"
        ));
    }
    value.parse().map_err(|_| format!("`-C llvm-args={word}`: `{name}` is a number of MIR statements"))
}

/// The whole name and the value of a word that begins with a program's prefix.
fn setting(word: &str) -> Result<(&str, &str), String> {
    let malformed = || format!("`-C llvm-args={word}`: a setting of a program is written `<program>.<name>=<value>`");
    let (name, value) = word.split_once('=').ok_or_else(malformed)?;
    let (_, bare_name) = name.split_once('.').ok_or_else(malformed)?;
    let well_formed = is_plain(bare_name) && is_plain(value);
    if !well_formed {
        return Err(malformed());
    }
    Ok((name, value))
}

/// Whether a name or a value is one or more lowercase letters, digits and underscores.
fn is_plain(text: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_';
    !text.is_empty() && text.bytes().all(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    /// Catches a setting of one program reaching another: an emit word left with upstream (which refuses it), a
    /// link word written into the units (which would compile every unit again for a setting emit never reads), or
    /// an upstream word swallowed.
    #[test]
    fn each_word_goes_to_the_program_it_names() {
        let told = read(&words("emit.inline=off jit-mode link.fold=off emit.promote=off")).unwrap();

        let emit: Vec<(&str, &str)> = told.emit.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        assert_eq!(emit, [("emit.inline", "off"), ("emit.promote", "off")]);
        assert_eq!(told.upstream, ["jit-mode"]);
    }

    /// Catches a word that would be dropped or half-read: each of these must be a diagnostic, since a setting that
    /// is quietly not applied leaves its pass on in a build that asked for it off.
    #[test]
    fn a_malformed_setting_is_refused() {
        for word in ["emit.inline", "emit.=off", "emit.inline=", "link.fold", "emit.In-Line=off", "emit.inline=o ff"] {
            assert!(read(&[word.to_owned()]).is_err(), "{word}");
        }
        assert!(read(&words("emit.inline=off emit.inline=off")).is_err());
    }

    /// Catches the copy size reaching emit's flags (every unit compiled again for a setting emit never reads) or
    /// upstream (which refuses it), and a default that is not the measured one: no word must mean 25.
    #[test]
    fn the_copy_size_is_the_drivers_own() {
        let told = read(&words("analyse.copy_size=0 emit.inline=off jit-mode")).unwrap();

        assert_eq!(told.copy_size, 0);
        assert_eq!(told.emit.keys().collect::<Vec<_>>(), ["emit.inline"]);
        assert_eq!(told.upstream, ["jit-mode"]);
        assert_eq!(read(&words("jit-mode")).unwrap().copy_size, DEFAULT_COPY_SIZE);
        assert_eq!(read(&words("jit-mode")).unwrap().copy_branching_size, DEFAULT_COPY_BRANCHING_SIZE);
        assert_eq!(read(&words("analyse.copy_branching_size=200")).unwrap().copy_branching_size, 200);
    }

    /// Catches an analyse word that would be quietly ignored: a misspelt name or a size that is not a number would
    /// build with the default and report the setting as applied.
    #[test]
    fn a_wrong_analyse_setting_is_refused() {
        for word in ["analyse.copy=15", "analyse.copy_size=fifteen", "analyse.copy_size=-1", "analyse.copy_size"] {
            assert!(read(&[word.to_owned()]).is_err(), "{word}");
        }
        assert!(read(&words("analyse.copy_size=15 analyse.copy_size=20")).is_err());
        assert!(read(&words("analyse.copy_branching_size=1 analyse.copy_branching_size=2")).is_err());
    }
}
