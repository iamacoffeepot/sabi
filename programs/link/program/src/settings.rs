//! The link program's own settings among the crate's options.
//!
//! A setting of this program is a word of `-C llvm-args` that begins `link.`, written `link.<name>=<value>`: the
//! place rustc takes a code generator's own options, where analyse leaves the words that are this program's. The
//! options are named by the link's input, so a module is never answered for a link that asked for another setting.
//! What the names are is the passes' to say (`rp-link-fold`, `switches.rs`).

use wasm_rustc_contracts::Options;
use wasm_rustc_link_fold::Switches;

/// The `-C` option whose value is a list of words for the code generator. rustc reads `llvm_args` as the same name.
const WORDS_OPTION: &str = "llvm-args";

/// What begins a word that is a setting of this program.
const PREFIX: &str = "link.";

/// The passes over the linked module that the crate's options turn off. The error is the text of a diagnostic: a
/// word of this program's that is not `link.<name>=<value>`, or a setting the passes do not have.
pub fn switches(options: &Options) -> Result<Switches, String> {
    Switches::read(settings(&options.codegen)?)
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
    use super::settings;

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
