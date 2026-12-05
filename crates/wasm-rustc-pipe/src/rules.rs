//! The reactor's rules, as data: when an artifact of this kind appears, run this program on it.
//!
//! This table is the whole graph of `CHARTER.md`. What is not a rule is a join, and the joins are in
//! `reactor.rs`: an analyse result announces its units, and the last emit result of a crate announces
//! its link input, or ends the crate when emit refused a unit.

use std::path::{Path, PathBuf};

use wasm_rustc_contracts::{AnalyseInput, AnalyseResult, EmitResult, Kind, LinkInput, LinkResult, Tag, UnitIr};
use wasm_rustc_digest::Digest;

use crate::native::NativeAnalyse;

/// Which program a rule runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Analyse,
    Emit,
    Link,
}

impl Role {
    pub fn word(self) -> &'static str {
        match self {
            Self::Analyse => "analyse",
            Self::Emit => "emit",
            Self::Link => "link",
        }
    }
}

pub struct Rule {
    /// The kind whose appearance asks for a run.
    pub when: Tag,
    pub role: Role,
    /// The kind the program's root result must be.
    pub gives: Tag,
}

pub const RULES: [Rule; 3] = [
    Rule { when: AnalyseInput::TAG, role: Role::Analyse, gives: AnalyseResult::TAG },
    Rule { when: UnitIr::TAG, role: Role::Emit, gives: EmitResult::TAG },
    Rule { when: LinkInput::TAG, role: Role::Link, gives: LinkResult::TAG },
];

/// The rule an artifact of this kind sets off, if any.
pub fn rule_for(kind: Tag) -> Option<&'static Rule> {
    RULES.iter().find(|rule| rule.when == kind)
}

/// What does the analyse step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Analyse {
    /// The program module, run by the contract.
    Module(Digest),
    /// A native command outside the runner (`native.rs`).
    Native(NativeAnalyse),
}

/// What a role is run by.
pub enum Runs<'a> {
    Module(Digest),
    Native(&'a NativeAnalyse),
}

/// The programs of one release: modules by digest, and analyse possibly a native command.
#[derive(Clone)]
pub struct Programs {
    pub analyse: Analyse,
    pub emit: Digest,
    pub link: Digest,
    /// The `LibrarySet` the programs file names for its target. None when the file names none: the
    /// crate is then compiled against the empty set, which only the stand-in programs accept.
    pub libraries: Option<Digest>,
}

fn digest_of(value: &str) -> Result<Digest, String> {
    Digest::from_hex(value).ok_or_else(|| format!("`{value}` is not a digest of 64 hex digits"))
}

impl Programs {
    pub fn runs(&self, role: Role) -> Runs<'_> {
        match (role, &self.analyse) {
            (Role::Analyse, Analyse::Native(native)) => Runs::Native(native),
            (Role::Analyse, Analyse::Module(digest)) => Runs::Module(*digest),
            (Role::Emit, _) => Runs::Module(self.emit),
            (Role::Link, _) => Runs::Module(self.link),
        }
    }

    /// Reads `analyse=<digest>`, `emit=<digest>` and `link=<digest>` lines, and an optional
    /// `libraries=<digest>` line; `#` starts a comment. `analyse-native=<command>` in place of the
    /// `analyse` line runs analyse as that command outside the runner, with its run directories under
    /// `scratch`, which must then be given.
    pub fn parse(text: &str, scratch: Option<&Path>) -> Result<Self, String> {
        let mut analyse = Vec::new();
        let mut emit = None;
        let mut link = None;
        let mut libraries = None;
        for line in text.lines().map(str::trim) {
            let is_blank = line.is_empty() || line.starts_with('#');
            if is_blank {
                continue;
            }
            let (key, value) = line.split_once('=').ok_or_else(|| format!("`{line}` is not <program>=<digest>"))?;
            match key {
                "analyse" => analyse.push(Analyse::Module(digest_of(value)?)),
                "analyse-native" => {
                    let scratch =
                        scratch.ok_or("an analyse-native line needs --scratch DIR for its run directories")?;
                    analyse.push(Analyse::Native(NativeAnalyse {
                        command: PathBuf::from(value),
                        scratch: scratch.to_path_buf(),
                    }));
                }
                "emit" => emit = Some(digest_of(value)?),
                "link" => link = Some(digest_of(value)?),
                "libraries" => libraries = Some(digest_of(value)?),
                _ => {
                    return Err(format!("`{key}` is not analyse, analyse-native, emit, link or libraries"));
                }
            }
        }
        let named_twice = analyse.len() > 1;
        if named_twice {
            return Err("a programs file names analyse once: an analyse or analyse-native line".to_string());
        }
        match (analyse.pop(), emit, link) {
            (Some(analyse), Some(emit), Some(link)) => Ok(Self { analyse, emit, link, libraries }),
            _ => Err("a programs file names all of analyse, emit and link".to_string()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    /// Catches a rule whose trigger is also some rule's result, which would make the reactor run a
    /// program on an artifact that a join is meant to handle (or loop).
    #[test]
    fn no_rule_is_set_off_by_another_rules_result() {
        for rule in &RULES {
            assert!(rule_for(rule.gives).is_none(), "{:?} gives a kind that sets off a rule", rule.role);
        }
    }

    /// Catches a programs file with a missing or misspelt program being accepted with a default.
    #[test]
    fn a_programs_file_must_name_all_three() {
        let digest = "ab".repeat(32);
        let complete = format!("# release\nanalyse={digest}\nemit={digest}\n\nlink={digest}\n");
        assert!(Programs::parse(&complete, None).is_ok_and(|programs| programs.libraries.is_none()));
        assert!(
            Programs::parse(&format!("{complete}libraries={digest}\n"), None)
                .is_ok_and(|programs| programs.libraries.is_some())
        );
        assert!(Programs::parse(&format!("analyse={digest}\nemit={digest}\n"), None).is_err());
        assert!(Programs::parse(&format!("analyse={digest}\nemit={digest}\nlinker={digest}\n"), None).is_err());
        assert!(Programs::parse(&format!("analyse={digest}\nemit={digest}\nlink=abc\n"), None).is_err());
    }

    /// Catches a native analyse being taken without a place for its run directories, and a file that
    /// names both a module and a command being read as whichever came last.
    #[test]
    fn a_native_analyse_needs_scratch_and_excludes_the_module() {
        let digest = "ab".repeat(32);
        let native = format!("analyse-native=/bin/analyse\nemit={digest}\nlink={digest}\n");
        assert!(Programs::parse(&native, None).is_err());
        let scratch = Path::new("/scratch");
        let programs = Programs::parse(&native, Some(scratch)).unwrap();
        let expected =
            Analyse::Native(NativeAnalyse { command: PathBuf::from("/bin/analyse"), scratch: scratch.to_path_buf() });
        assert_eq!(programs.analyse, expected);
        assert!(Programs::parse(&format!("{native}analyse={digest}\n"), Some(scratch)).is_err());

        // The runner no longer starts a module with a command line: a programs file written for that is refused
        // by name, never read as a module run by the contract.
        let development = format!("analyse-development={digest} run --run /\nemit={digest}\nlink={digest}\n");
        assert!(Programs::parse(&development, None).is_err());
    }
}
