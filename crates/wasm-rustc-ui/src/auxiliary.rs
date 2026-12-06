//! The auxiliary crates a test is built against (`aux-build`, `aux-crate`), planned as upstream's test tool
//! builds them (`build_all_auxiliary` and `build_auxiliary` in `src/tools/compiletest/src/runtest.rs`).
//!
//! Each auxiliary is a file under the test's `auxiliary/` directory with directives of its own. It is built
//! before the test as a library (`--crate-type lib`, since a WASM target has no dynamic libraries; with
//! `no-prefer-dynamic` the crate's own attribute decides), with the test's revision as a cfg, the auxiliary's
//! own `compile-flags` and `edition`, and none of the `-A unused` a test that is not run gets. An auxiliary's
//! own auxiliaries are built first. Every auxiliary of a test goes into one directory the test then
//! searches; one named with `aux-crate` is also given to the test with `--extern`. A file is built once:
//! upstream builds it again with the same flags into the same file.

use crate::directives::{self, Directive};
use crate::plan::{self, Assembly, Skip, Slice, skip};

/// How deep auxiliaries may name auxiliaries. Upstream's tests go two deep; a deeper chain is refused
/// rather than followed.
const MOST_NESTED: usize = 8;

/// Where `minicore` is put in a case's tree, and the file name its crate name comes from.
pub const MINICORE_DIRECTORY: &str = "minicore";
pub const MINICORE_FILE: &str = "minicore.rs";

/// One auxiliary crate to build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Auxiliary {
    /// The file, relative to the test's `auxiliary/` directory.
    pub file: String,
    /// The file's path in the case's tree, which both sides compile it by.
    pub in_tree: String,
    pub crate_name: String,
    /// The rustc flags both sides build it with.
    pub flags: Vec<String>,
    /// The auxiliaries it names with `aux-crate` or `proc-macro`, given to it with `--extern`.
    pub externs: Vec<Extern>,
    /// A `proc-macro` auxiliary: native rustc builds it for the host (`force-host`, `--crate-type proc-macro
    /// --extern proc_macro`) and loads it; our side makes it a macro program (`programs/macro/bin/macro-library`)
    /// that the analyse program runs.
    pub proc_macro: bool,
}

/// An auxiliary given to a crate with `--extern`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extern {
    /// The text before `=` in native rustc's `--extern`: the name the crate is used under, with any
    /// modifiers (`priv:shared`, `noprelude:x`, `my_api::utils`).
    pub name: String,
    /// The auxiliary's own crate name, which names its library on both sides.
    pub crate_name: String,
}

impl Extern {
    /// `wasm-rustc-pipe`'s spelling: `NAME` when the crate is used under its own name, else `NAME=CRATE`.
    pub fn for_the_pipeline(&self) -> String {
        if self.name == self.crate_name {
            self.name.clone()
        } else {
            format!("{}={}", self.name, self.crate_name)
        }
    }
}

/// `minicore`, `tests/auxiliary/minicore.rs` (upstream's `#![no_core]` stand-in for `core`), built with
/// `flags`.
pub fn minicore(flags: Vec<String>) -> Auxiliary {
    Auxiliary {
        file: MINICORE_FILE.to_string(),
        in_tree: format!("{MINICORE_DIRECTORY}/{MINICORE_FILE}"),
        crate_name: plan::crate_name_from_file(MINICORE_FILE),
        flags,
        externs: Vec::new(),
        proc_macro: false,
    }
}

/// An `aux-build`, `aux-crate` or `proc-macro` directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub file: String,
    /// For `aux-crate`, the text before `=`: the name the crate is given under, with any modifiers
    /// (`priv:name`, `noprelude:name`). For `proc-macro`, the crate's name from its file, after the modifiers
    /// written before `:` (`noprelude:bar.rs` gives `noprelude:bar`).
    pub extern_as: Option<String>,
    pub proc_macro: bool,
}

impl Wanted {
    pub fn from_directive(name: &str, value: &str) -> Self {
        let value = value.trim();
        match (name, value.split_once('=')) {
            ("aux-crate", Some((extern_as, file))) => {
                Self { file: file.trim().to_string(), extern_as: Some(extern_as.trim().to_string()), proc_macro: false }
            }
            ("proc-macro", _) => {
                let (modifiers, file) =
                    value.rsplit_once(':').map_or(("", value), |(modifiers, file)| (modifiers, file));
                let file = file.trim();
                let crate_name = plan::crate_name_from_file(file.rsplit('/').next().unwrap_or(file));
                let extern_as = if modifiers.trim().is_empty() {
                    crate_name
                } else {
                    format!("{}:{crate_name}", modifiers.trim())
                };
                Self { file: file.to_string(), extern_as: Some(extern_as), proc_macro: true }
            }
            _ => Self { file: value.to_string(), extern_as: None, proc_macro: false },
        }
    }
}

/// The auxiliaries of a test in the order they are built, and those the test is given with `--extern`.
pub fn plan(
    wanted: &[Wanted],
    revision: Option<&str>,
    slice: Slice,
    read: &dyn Fn(&str) -> Option<String>,
) -> Result<(Vec<Auxiliary>, Vec<Extern>), Skip> {
    let mut built = Vec::new();
    let externs = build_all(wanted, revision, slice, read, &mut built, 0)?;
    Ok((built, externs))
}

/// Builds what one crate wants, `aux-build` before `aux-crate` as upstream does, and returns the
/// `aux-crate` ones.
fn build_all(
    wanted: &[Wanted],
    revision: Option<&str>,
    slice: Slice,
    read: &dyn Fn(&str) -> Option<String>,
    built: &mut Vec<Auxiliary>,
    depth: usize,
) -> Result<Vec<Extern>, Skip> {
    for one in wanted.iter().filter(|one| one.extern_as.is_none()) {
        build_one(&one.file, false, revision, slice, read, built, depth)?;
    }
    let mut externs = Vec::new();
    // `aux-crate` before `proc-macro`, as upstream builds them.
    let crates = wanted.iter().filter(|one| !one.proc_macro);
    for one in crates.chain(wanted.iter().filter(|one| one.proc_macro)) {
        let Some(extern_as) = &one.extern_as else {
            continue;
        };
        build_one(&one.file, one.proc_macro, revision, slice, read, built, depth)?;
        let crate_name = built
            .iter()
            .find(|auxiliary| auxiliary.file == one.file)
            .map_or_default(|auxiliary| auxiliary.crate_name.clone());
        externs.push(Extern { name: extern_as.clone(), crate_name });
    }
    Ok(externs)
}

fn build_one(
    file: &str,
    proc_macro: bool,
    revision: Option<&str>,
    slice: Slice,
    read: &dyn Fn(&str) -> Option<String>,
    built: &mut Vec<Auxiliary>,
    depth: usize,
) -> Result<(), Skip> {
    if built.iter().any(|auxiliary| auxiliary.file == file) {
        return Ok(());
    }
    if depth >= MOST_NESTED {
        return Err(skip("auxiliaries-nested-too-deep", file));
    }
    let text = read(file).ok_or_else(|| skip("auxiliary-unreadable", file))?;
    let directives = directives::parse(&text);
    let revisions = directives::revisions(&directives);
    let active = |directive: &&Directive| directive.revision.is_none() || directive.revision.as_deref() == revision;

    let mut own_flags: Vec<String> = Vec::new();
    let mut edition = None;
    let mut adds_check_cfg = true;
    let mut no_prefer_dynamic = false;
    let mut nested = Vec::new();
    for directive in directives.iter().filter(active) {
        let name = directive.name.as_str();
        match name {
            "compile-flags" => own_flags.extend(plan::split_flags(&directive.value)),
            "edition" => edition = Some(plan::edition_of(&directive.value)?),
            "no-auto-check-cfg" => adds_check_cfg = false,
            "no-prefer-dynamic" => no_prefer_dynamic = true,
            "aux-build" | "aux-crate" | "proc-macro" => nested.push(Wanted::from_directive(name, &directive.value)),
            // A proc macro crate is built for the host in any case.
            "force-host" if proc_macro => {}
            "force-host" => return Err(skip("needs-another-target", format!("{name} in auxiliary {file}"))),
            "rustc-env" | "unset-rustc-env" => {
                return Err(skip("needs-an-environment", format!("{name} in auxiliary {file}")));
            }
            "aux-bin" | "aux-codegen-backend" | "add-minicore" => {
                return Err(skip("needs-an-auxiliary-crate", format!("{name} in auxiliary {file}")));
            }
            // Conditions (`ignore-*`, `only-*`, `needs-*`) and modes are read from the test, not its
            // auxiliaries.
            _ => {}
        }
    }
    let externs = build_all(&nested, revision, slice, read, built, depth + 1)?;

    let own_flags: Vec<&str> = own_flags.iter().map(String::as_str).collect();
    let own_flags = plan::normalise_flags(&own_flags, slice.target())?;
    // With `no-prefer-dynamic` upstream gives no crate type, so rustc takes the source's attribute, or `bin`;
    // `wasm-rustc-pipe` wants the type spelt, so the same choice is written out.
    let gives_lib = own_flags.windows(2).any(|pair| pair[0] == "--crate-type" && pair[1] == "lib");
    let gives_a_type = plan::has_flag(&own_flags, "--crate-type");
    let crate_types = match (no_prefer_dynamic, gives_lib, gives_a_type) {
        _ if proc_macro => vec!["proc-macro".to_string()],
        (true, _, true) | (false, true, _) => Vec::new(),
        (true, _, false) => vec![plan::crate_attribute(&text, "crate_type").unwrap_or_else(|| "bin".to_string())],
        (false, false, _) => vec!["lib".to_string()],
    };
    let file_name = file.rsplit('/').next().unwrap_or(file);
    let flags = plan::assemble(Assembly {
        own_flags,
        edition,
        crate_types,
        file_name,
        text: &text,
        revision,
        revisions: &revisions,
        adds_check_cfg,
        allows_unused: false,
        slice,
    });
    let crate_name = flags
        .windows(2)
        .filter(|pair| pair[0] == "--crate-name")
        .map(|pair| pair[1].clone())
        .next_back()
        .unwrap_or_else(|| plan::crate_name_from_file(file_name));
    built.push(Auxiliary {
        file: file.to_string(),
        in_tree: format!("auxiliary/{file}"),
        crate_name,
        flags,
        externs,
        proc_macro,
    });
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;
    use crate::plan::cases;

    fn reader(files: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |wanted: &str| files.iter().find(|(name, _)| *name == wanted).map(|(_, text)| text.to_string())
    }

    /// Catches a proc macro auxiliary built as a library for the target (native rustc could not load it), given
    /// under another name than its file's, losing the modifiers before `:`, or built before an `aux-crate`.
    #[test]
    fn a_proc_macro_auxiliary_is_a_proc_macro_crate_given_by_its_file_name() {
        let files = reader(&[("my-macro.rs", "//@ force-host\n//@ no-prefer-dynamic\n"), ("c.rs", "pub fn c() {}")]);
        let text = "//@ proc-macro: noprelude:my-macro.rs\n//@ aux-crate: c=c.rs\nfn main() {}";
        let plan = cases("t.rs", text, Slice::FrontEnd, &files).remove(0).plan.unwrap();
        let names: Vec<(&str, bool)> =
            plan.auxiliaries.iter().map(|one| (one.crate_name.as_str(), one.proc_macro)).collect();
        assert_eq!(names, [("c", false), ("my_macro", true)]);
        assert!(plan.auxiliaries[1].flags.join(" ").contains("--crate-type proc-macro"));
        let externs: Vec<&str> = plan.externs.iter().map(|one| one.name.as_str()).collect();
        assert_eq!(externs, ["c", "noprelude:my_macro"]);
    }

    /// Catches an auxiliary built after the crate that uses it, or built twice into two libraries of one
    /// crate name (the second `--extern` of that name is then refused).
    #[test]
    fn nested_auxiliaries_come_first_and_each_once() {
        let files = reader(&[("a.rs", "//@ aux-build: b.rs\npub fn a() {}"), ("b.rs", "pub fn b() {}")]);
        let text = "//@ aux-build: b.rs\n//@ aux-crate: a=a.rs\nextern crate b;\nfn main() {}";
        let plan = cases("t.rs", text, Slice::FrontEnd, &files).remove(0).plan.unwrap();
        let order: Vec<&str> = plan.auxiliaries.iter().map(|auxiliary| auxiliary.file.as_str()).collect();
        assert_eq!(order, ["b.rs", "a.rs"]);
        let names: Vec<String> = plan.externs.iter().map(Extern::for_the_pipeline).collect();
        assert_eq!(names, ["a"]);
    }

    /// Catches an auxiliary given the test's `-A unused` (which hides its warnings from nobody, but changes
    /// what lints its metadata records) or built as a binary for want of a crate type.
    #[test]
    fn an_auxiliary_is_a_library_with_its_own_flags() {
        let files = reader(&[("dep-x.rs", "//@ compile-flags: -C opt-level=1\n//@ edition: 2021\npub fn x() {}")]);
        let text = "//@ revisions: one\n//@ aux-build: dep-x.rs\nfn main() {}";
        let plan = cases("t.rs", text, Slice::FrontEnd, &files).remove(0).plan.unwrap();
        let flags = plan.auxiliaries[0].flags.join(" ");
        assert!(flags.starts_with("--edition 2021 --crate-type lib --crate-name dep_x "), "{flags}");
        assert!(flags.contains("--cfg one --check-cfg cfg(test,FALSE)"), "{flags}");
        assert!(!flags.contains("-A unused "), "{flags}");
        assert!(flags.ends_with("-C opt-level=1"), "{flags}");

        let files = reader(&[("r.rs", "//@ no-prefer-dynamic\n#![crate_type = \"rlib\"]\npub fn r() {}")]);
        let plan = cases("t.rs", "//@ aux-build: r.rs\nfn main() {}", Slice::FrontEnd, &files).remove(0).plan.unwrap();
        assert!(plan.auxiliaries[0].flags.join(" ").starts_with("--edition 2015 --crate-type rlib "));
    }

    /// Catches `--extern NAME` in a test's flags being refused when it names an auxiliary, or passed to the
    /// programs as a flag they do not carry.
    #[test]
    fn a_bare_extern_flag_of_an_auxiliary_becomes_an_extern() {
        let files = reader(&[("dep.rs", "pub fn d() {}")]);
        let text = "//@ aux-build: dep.rs\n//@ compile-flags: --extern dep\nfn main() {}";
        let plan = cases("t.rs", text, Slice::FrontEnd, &files).remove(0).plan.unwrap();
        let names: Vec<String> = plan.externs.iter().map(Extern::for_the_pipeline).collect();
        assert_eq!(names, ["dep"]);
        assert!(!plan.flags.iter().any(|flag| flag == "--extern"));
        let text = "//@ aux-build: dep.rs\n//@ compile-flags: --extern other\nfn main() {}";
        let skip = cases("t.rs", text, Slice::FrontEnd, &files).remove(0).plan.unwrap_err();
        assert_eq!(skip.why, "flag-not-carried");
    }

    /// Catches `minicore` built without the test's target and flags (a cross-target test would then fail on
    /// its own minicore), or not given to the test.
    #[test]
    fn minicore_takes_the_test_flags_and_comes_last() {
        let files = reader(&[("b.rs", "pub fn b() {}")]);
        let text = "//@ add-minicore\n//@ aux-build: b.rs\n//@ compile-flags: -C opt-level=1\n//@ minicore-compile-flags: -C debuginfo=2\nfn main() {}";
        let plan = cases("t.rs", text, Slice::FrontEnd, &files).remove(0).plan.unwrap();
        let last = plan.auxiliaries.last().unwrap();
        assert_eq!(last.in_tree, "minicore/minicore.rs");
        assert!(last.flags.join(" ").ends_with("-C opt-level=1 --crate-type rlib -C panic=abort -C debuginfo=2"));
        assert!(plan.externs.iter().any(|one| one.name == "minicore"));
    }

    /// Catches a renamed `aux-crate` given to `wasm-rustc-pipe` under the auxiliary's file name, or under the crate's
    /// own name, either of which makes the test resolve paths native rustc does not.
    #[test]
    fn a_renamed_extern_names_the_crate() {
        let files = reader(&[("b-file.rs", "pub fn b() {}")]);
        let plan = cases("t.rs", "//@ aux-crate: priv:other=b-file.rs\nfn main() {}", Slice::FrontEnd, &files)
            .remove(0)
            .plan
            .unwrap();
        assert_eq!(plan.externs[0].for_the_pipeline(), "priv:other=b_file");
    }
}
