//! Host paths in the text a result line records.
//!
//! What native rustc prints can name a file by where it lies on this host: an auxiliary under the run's work
//! directory, a library of the toolchain's sysroot, a test of the upstream checkout. A record must read the same on
//! any host, so before a value is written into a result line each such prefix is replaced by a fixed placeholder:
//! the workspace root by `$ROOT`, native rustc's sysroot by `$SYSROOT`, and the upstreams' directory by `$UPSTREAM`.
//! Only the recorded text is rewritten, after the two sides were compared; what is compared is never touched.

use std::cmp::Reverse;
use std::path::Path;

/// The host-specific prefixes of one run, each with its placeholder, the longest first: a prefix that lies inside
/// another (an upstream directory under the workspace root) is replaced by its own placeholder.
pub struct HostPaths {
    prefixes: Vec<(String, &'static str)>,
}

/// Whether `character` can continue a file name, so that a prefix next to it is only part of a longer name.
fn continues_a_name(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '-' | '_' | '.')
}

impl HostPaths {
    pub fn new(root: &Path, sysroot: &Path, upstream: &Path) -> Self {
        let mut prefixes: Vec<(String, &'static str)> =
            [(root, "$ROOT"), (sysroot, "$SYSROOT"), (upstream, "$UPSTREAM")]
                .into_iter()
                .map(|(path, placeholder)| (path.to_string_lossy().trim_end_matches('/').to_string(), placeholder))
                .filter(|(prefix, _)| !prefix.is_empty())
                .collect();
        prefixes.sort_by_key(|(prefix, _)| Reverse(prefix.len()));
        Self { prefixes }
    }

    /// The prefix `rest` begins with as a whole path, and its placeholder: the prefix ends where `rest` does, or
    /// at a `/` or a character no file name continues with.
    fn prefix_of(&self, rest: &str) -> Option<(usize, &'static str)> {
        self.prefixes.iter().find_map(|(prefix, placeholder)| {
            let after = rest.strip_prefix(prefix.as_str())?;
            let next = after.chars().next();
            let ends_a_path = next.is_none_or(|next| next == '/' || !continues_a_name(next));
            ends_a_path.then_some((prefix.len(), *placeholder))
        })
    }

    /// `text` with every host prefix replaced by its placeholder. A prefix counts only as a whole path: where it
    /// starts, the character before it cannot be part of a path, and where it ends, the next cannot continue a name.
    pub fn replace(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut index = 0;
        let mut previous = ' ';
        while let Some(character) = text[index..].chars().next() {
            let at_a_start = previous != '/' && !continues_a_name(previous);
            let found = if at_a_start {
                self.prefix_of(&text[index..])
            } else {
                None
            };
            if let Some((length, placeholder)) = found {
                out.push_str(placeholder);
                index += length;
                previous = placeholder.chars().next_back().unwrap_or(' ');
                continue;
            }
            out.push(character);
            index += character.len_utf8();
            previous = character;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::HostPaths;
    use std::path::Path;

    fn paths() -> HostPaths {
        HostPaths::new(
            Path::new("/disk/lane/checkout"),
            Path::new("/disk/toolchains/1.0"),
            Path::new("/disk/lane/checkout/upstream"),
        )
    }

    /// Catches a host path left in a record, or the shorter root winning over the upstream directory inside it.
    #[test]
    fn a_path_under_a_prefix_becomes_its_placeholder() {
        let text = "candidate #1: /disk/lane/checkout/build/cases/a/libfoo.rlib; \
                    '/disk/toolchains/1.0/lib/rustlib/x/libstd.rlib' and /disk/lane/checkout/upstream/rust/tests/ui/a.rs";
        assert_eq!(
            paths().replace(text),
            "candidate #1: $ROOT/build/cases/a/libfoo.rlib; \
             '$SYSROOT/lib/rustlib/x/libstd.rlib' and $UPSTREAM/rust/tests/ui/a.rs"
        );
    }

    /// Catches a prefix replaced inside a longer name, which would make a record name a directory that is not there.
    #[test]
    fn a_longer_name_that_begins_with_a_prefix_is_left_alone() {
        let text = "/disk/lane/checkout-old/a /other/disk/lane/checkout/b /disk/lane/checkout";
        assert_eq!(paths().replace(text), "/disk/lane/checkout-old/a /other/disk/lane/checkout/b $ROOT");
    }
}
