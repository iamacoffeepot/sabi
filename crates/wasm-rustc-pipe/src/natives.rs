//! The native libraries a build may name, and what becomes of each name a crate gives.
//!
//! Natively a crate names a library (`#[link(name = "z")]`, `-l z`) and the linker, or rustc itself for
//! a library crate, looks for `libz.a` in the `-L` directories. A program has no directories, so the
//! pipeline is given the libraries by name (`--native-library NAME=FILE`) and resolves each name analyse
//! reports (`LinkDirectives.native_libraries`) before the program that needs the objects runs:
//!
//! - for a crate that is linked, every name becomes a `NativeLibrary` of the link's input or a missing
//!   name the link program fails on, whatever its kind (native rustc passes `-l <name>` to the linker
//!   for `static`, `dylib` and no kind alike);
//! - for a crate that is packed, a `static` library that is not `-bundle` is looked for at the pack:
//!   found, its objects ride in the packed library as they ride in an `.rlib`; not found, the crate
//!   fails with rustc's own error and nothing is packed. Every other name stays a name in the crate's
//!   metadata and reaches the link of whichever crate is linked.
//!
//! Each rule was observed with native rustc (`contracts/requests/verify-link-named-libraries.md`).
//!
//! Apart from the names a crate gives, a target has objects every link of it takes, which native rustc
//! adds to the linker command itself: for `wasm32-wasip1` the start object `crt1-command.o` and the C
//! library (`-l c`). The build is given those too (`--start-object FILE`, `--archive NAME=FILE`) and
//! every link gets them as `LinkInput.native`, linked after the libraries: a start object whole, an
//! archive's members as needed. Without them a `bin` for that target cannot link (`undefined symbol:
//! errno` was the first sign).

use wasm_rustc_contracts::{NamedNativeLibrary, NativeLibrary, Object, Ref};

/// The libraries given to this build, in the order they were given.
#[derive(Clone, Default)]
pub struct Available {
    libraries: Vec<(String, Vec<Ref<Object>>)>,
    /// What every link of the target takes, whatever the crate names: start objects, then archives.
    toolchain: Vec<NativeLibrary>,
}

/// What the names of a crate that is linked came to.
#[derive(Default)]
pub struct ForLink {
    /// Each name that was found, in the directives' order.
    pub named: Vec<NativeLibrary>,
    /// Each name that was not, in the directives' order.
    pub missing: Vec<String>,
}

fn has_modifier(directive: &NamedNativeLibrary, modifier: &str) -> bool {
    directive.modifiers.iter().any(|given| given == modifier)
}

/// Whether rustc itself looks for the library when the crate is packed: a `static` library whose
/// objects go into the `.rlib`, which is every `static` one not marked `-bundle`.
fn is_bundled_at_pack(directive: &NamedNativeLibrary) -> bool {
    let is_static = directive.kind.as_deref() == Some("static");
    is_static && !has_modifier(directive, "-bundle")
}

impl Available {
    /// Adds a library. A name given twice keeps the first, as the first `-L` directory that holds a
    /// library wins natively.
    pub fn add(&mut self, name: String, objects: Vec<Ref<Object>>) {
        if self.find(&name).is_none() {
            self.libraries.push((name, objects));
        }
    }

    /// Adds something every link takes: a start object (`always`: linked whole) or an archive of the
    /// target (its members are taken as needed). The order given is the order link sees.
    pub fn add_for_every_link(&mut self, name: String, objects: Vec<Ref<Object>>, always: bool) {
        self.toolchain.push(NativeLibrary { name, objects, always });
    }

    /// `LinkInput.native` of every link of this build.
    pub fn for_every_link(&self) -> Vec<NativeLibrary> {
        self.toolchain.clone()
    }

    fn find(&self, name: &str) -> Option<&[Ref<Object>]> {
        self.libraries.iter().find(|(given, _)| given == name).map(|(_, objects)| objects.as_slice())
    }

    /// For a crate that is linked: every directive becomes a library of the link or a missing name.
    pub fn for_link(&self, directives: &[NamedNativeLibrary]) -> ForLink {
        let mut resolved = ForLink::default();
        for directive in directives {
            match self.find(&directive.name) {
                Some(objects) => resolved.named.push(NativeLibrary {
                    name: directive.name.clone(),
                    objects: objects.to_vec(),
                    always: has_modifier(directive, "+whole-archive"),
                }),
                None => resolved.missing.push(directive.name.clone()),
            }
        }
        resolved
    }

    /// For a crate that is packed: the objects of every library that rides in the packed crate, or the
    /// name of the first such library that was not given. rustc stops at the first one it cannot find
    /// (the error is fatal), so one name is all a failed pack reports.
    pub fn for_pack(&self, directives: &[NamedNativeLibrary]) -> Result<Vec<Ref<Object>>, String> {
        let mut objects = Vec::new();
        for directive in directives.iter().filter(|directive| is_bundled_at_pack(directive)) {
            match self.find(&directive.name) {
                Some(found) => objects.extend_from_slice(found),
                None => return Err(directive.name.clone()),
            }
        }
        Ok(objects)
    }
}

/// rustc's own words for a `static` library it could not find when packing a library crate
/// (`MissingNativeLibrary` in `rustc_metadata`), for a name with no file extension.
pub fn missing_static_library(name: &str) -> String {
    format!("could not find native static library `{name}`, perhaps an -L flag is missing?")
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_rustc_digest::Digest;

    fn object(byte: u8) -> Ref<Object> {
        Ref::new(Digest::from_hex(&format!("{byte:02x}").repeat(32)).expect("64 hex digits"))
    }

    fn directive(name: &str, kind: Option<&str>, modifiers: &[&str]) -> NamedNativeLibrary {
        NamedNativeLibrary {
            name: name.to_string(),
            kind: kind.map(str::to_string),
            modifiers: modifiers.iter().map(ToString::to_string).collect(),
        }
    }

    fn available() -> Available {
        let mut available = Available::default();
        available.add("fixture".to_string(), vec![object(1), object(2)]);
        available
    }

    /// Catches a name that was not given being dropped (the link would then succeed where native
    /// rustc's fails, which is the bug `fail_link_missing_library` found), and the kind deciding
    /// anything at a link.
    #[test]
    fn a_linked_crate_keeps_every_name_found_or_missing() {
        let directives = [
            directive("nope", None, &[]),
            directive("fixture", Some("static"), &["+whole-archive"]),
            directive("nope_too", Some("dylib"), &[]),
            directive("fixture", None, &[]),
        ];
        let resolved = available().for_link(&directives);
        assert_eq!(resolved.missing, ["nope", "nope_too"]);
        let found: Vec<(&str, usize, bool)> = resolved
            .named
            .iter()
            .map(|library| (library.name.as_str(), library.objects.len(), library.always))
            .collect();
        assert_eq!(found, [("fixture", 2, true), ("fixture", 2, false)]);
    }

    /// Catches a library crate failing for a name only the final link may fail on: no kind, `dylib`,
    /// and `static` with `-bundle` all compile natively in an `rlib`.
    #[test]
    fn a_packed_crate_looks_only_for_bundled_static_libraries() {
        let travels = [
            directive("nope", None, &[]),
            directive("nope", Some("dylib"), &[]),
            directive("nope", Some("static"), &["-bundle"]),
        ];
        assert_eq!(available().for_pack(&travels), Ok(Vec::new()));

        let bundled = [directive("fixture", Some("static"), &[])];
        assert_eq!(available().for_pack(&bundled), Ok(vec![object(1), object(2)]));

        let missing = [
            directive("fixture", Some("static"), &[]),
            directive("nope", Some("static"), &["+bundle"]),
            directive("nope_too", Some("static"), &[]),
        ];
        assert_eq!(available().for_pack(&missing), Err("nope".to_string()));
    }

    /// Catches the words drifting from rustc's: the comparison of a failed pack is exact.
    #[test]
    fn the_missing_library_error_is_in_rustcs_words() {
        assert_eq!(
            missing_static_library("nope"),
            "could not find native static library `nope`, perhaps an -L flag is missing?"
        );
    }
}
