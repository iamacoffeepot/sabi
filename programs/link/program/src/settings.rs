//! The link program's own settings among the crate's options.
//!
//! A setting of this program is a word of `-C llvm-args` that begins `link.`, written `link.<name>=<value>`: the
//! place rustc takes a code generator's own options, where analyse leaves the words that are this program's. The
//! options are named by the link's input, so a module is never answered for a link that asked for another setting.
//! What the names are is the passes' to say (`rp-link-fold`, `switches.rs`).
//!
//! One setting is not a switch or a limit: `link.profile=<word>` is what ran when the program was last measured
//! (`rp-link-fold`, `profile.rs`), which guides what the passes take into which caller. It is a setting, and so a
//! part of the options, for the same reason as the others: the link's input then names the profile, a module is
//! never answered for a link that was given another one, and no contract gains a field for it.

use sabi_contracts::Options;
use sabi_link_fold::Profile;
use sabi_link_fold::Switches;

/// The `-C` option whose value is a list of words for the code generator. rustc reads `llvm_args` as the same name.
const WORDS_OPTION: &str = "llvm-args";

/// What begins a word that is a setting of this program.
const PREFIX: &str = "link.";

/// What the crate's options ask of the passes over the linked module.
#[derive(Debug, PartialEq, Eq)]
pub struct Passes {
    /// The passes left on, and their limits.
    pub switches: Switches,
    /// What ran when the program was last measured; the empty profile when the link names none.
    pub profile: Profile,
}

/// The passes over the linked module as the crate's options set them. The error is the text of a diagnostic: a
/// word of this program's that is not `link.<name>=<value>`, a setting the passes do not have, or a profile that
/// is not one. Of several profiles the last is read, as the last value of any other setting is.
pub fn passes(options: &Options) -> Result<Passes, String> {
    passes_of(&options.codegen)
}

/// [`passes`], of the `-C` options.
fn passes_of(codegen: &[String]) -> Result<Passes, String> {
    let (profiles, settings): (Vec<_>, Vec<_>) =
        settings(codegen)?.into_iter().partition(|(name, _)| *name == Profile::SETTING);
    let profile = match profiles.last() {
        Some((_, word)) => Profile::read(word)?,
        None => Profile::none(),
    };
    Ok(Passes { switches: Switches::read(settings)?, profile })
}

/// This program's settings among the `-C` options, each as the name after `link.` and its value, in the order given.
fn settings(codegen: &[String]) -> Result<Vec<(&str, &str)>, String> {
    let mut settings = Vec::new();
    for flag in codegen {
        let Some((name, words)) = flag.split_once('=') else {
            continue;
        };
        if name.replace('_', "-") != WORDS_OPTION {
            continue;
        }
        // rustc splits the option's value at white space, and every `-C llvm-args` adds to one list.
        for word in words.split_whitespace() {
            let Some(setting) = word.strip_prefix(PREFIX) else {
                continue;
            };
            let pair = setting
                .split_once('=')
                .ok_or_else(|| format!("`-C llvm-args={word}`: a setting is written `link.<name>=<value>`"))?;
            settings.push(pair);
        }
    }
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::Passes;
    use super::passes_of;
    use super::settings;
    use sabi_link_fold::Profile;
    use sabi_link_fold::Switches;

    fn passes(codegen: &[&str]) -> Result<Passes, String> {
        passes_of(&codegen.iter().map(|flag| (*flag).to_owned()).collect::<Vec<_>>())
    }

    /// Catches a profile handed to the switches (which refuse a name they do not have, failing every link that
    /// names one), a profile that is not read, and a damaged one that is passed over: the link would then run as
    /// if it had asked for none.
    #[test]
    fn the_profile_is_read_beside_the_switches() {
        let word = "fuel1_252589f2851428d5b";
        let given = passes(&[&format!("llvm-args=link.inline_rounds=1 link.profile={word}")]).unwrap();

        assert_eq!(given.profile, Profile::read(word).unwrap());
        assert!(!given.profile.is_none());
        assert_eq!(given.switches, Switches::read([("inline_rounds", "1")]).unwrap());
        assert!(passes(&["opt-level=3"]).unwrap().profile.is_none());
        assert!(passes(&["llvm-args=link.profile=fuel1_25"]).is_err());
    }

    /// Catches a setting of this program's that is passed over: one in a second `-C llvm-args`, one that shares
    /// its option with a word of another program's, or one under rustc's other spelling of the option. A switch
    /// that is not read leaves its pass on in a link that asked for it off.
    #[test]
    fn every_link_word_of_every_llvm_args_option_is_read() {
        let codegen =
            ["opt-level=3", "llvm-args=emit.inline=off link.fold=off", "llvm_args=link.inline=off", "strip=none"];
        let codegen = codegen.map(str::to_owned);

        assert_eq!(settings(&codegen), Ok(vec![("fold", "off"), ("inline", "off")]));
        assert!(settings(&["llvm-args=link.fold".to_owned()]).is_err());
    }
}
