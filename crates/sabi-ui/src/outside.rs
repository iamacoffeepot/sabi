//! Tests that name a file outside their own directory, such as `#[path = "../../auxiliary/minisimd.rs"] mod
//! minisimd;` (26 `simd/` tests reach `tests/auxiliary/minisimd.rs` that way).
//!
//! Such a test gets a tree rooted far enough up to hold both: the test's directory at its place under that
//! root (`ui/simd/`) and each named file at its own (`auxiliary/minisimd.rs`). Both sides then compile
//! `ui/simd/<file>.rs` from the tree's root, so a path either prints is the same path.

use std::path::{Component, Path, PathBuf};

/// Where a test and the files it names outside its directory go in its tree.
#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    /// The test's directory under the tree's root (`ui/simd`).
    pub prefix: PathBuf,
    /// Each named file: where it is on the host, and where it goes under the tree's root.
    pub files: Vec<(PathBuf, PathBuf)>,
}

/// The most directories up a named file may be; deeper than this leaves `tests/`.
const MOST_LEVELS_UP: usize = 3;

/// The layout for a test in `test_directory` whose text is `text`, with `is_file` saying whether a host path is a
/// file. An error says why the test cannot be given one: a quoted path with `../` that is not a file, one
/// that climbs too far, or no quoted path at all (the `../` is somewhere this cannot follow).
pub fn layout(test_directory: &Path, text: &str, is_file: impl Fn(&Path) -> bool) -> Result<Layout, String> {
    let named: Vec<&str> = text.split('"').skip(1).step_by(2).filter(|quoted| quoted.contains("../")).collect();
    if named.is_empty() {
        return Err("../ outside a quoted path".to_string());
    }

    let mut levels_up = 0;
    for path in &named {
        let climbs = Path::new(path).components().take_while(|component| *component == Component::ParentDir).count();
        levels_up = levels_up.max(climbs);
    }
    let too_far = levels_up > MOST_LEVELS_UP;
    let anchor = test_directory
        .ancestors()
        .nth(levels_up)
        .filter(|_| !too_far)
        .ok_or_else(|| format!("../ {levels_up} levels up"))?;
    let prefix = test_directory.strip_prefix(anchor).map_err(|error| error.to_string())?.to_path_buf();

    let mut files = Vec::new();
    for path in named {
        let host = normal(&test_directory.join(path));
        let inside = host.strip_prefix(anchor).ok().map(Path::to_path_buf);
        let place = inside.filter(|_| is_file(&host)).ok_or_else(|| format!("{path} is not a file under the tree"))?;
        files.push((host, place));
    }
    Ok(Layout { prefix, files })
}

/// `path` with each `..` taken off the directory before it, as a path is read; nothing on disk is asked.
fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // The bug: the minisimd tests stayed skipped, or the file landed where `#[path]` does not look.
    #[test]
    fn a_path_two_levels_up_puts_the_test_two_levels_down() {
        let text = "//@ run-pass\n#[path = \"../../auxiliary/minisimd.rs\"]\nmod minisimd;\n";
        let found =
            layout(Path::new("/u/tests/ui/simd"), text, |path| path == Path::new("/u/tests/auxiliary/minisimd.rs"));
        let expected = Layout {
            prefix: PathBuf::from("ui/simd"),
            files: vec![(PathBuf::from("/u/tests/auxiliary/minisimd.rs"), PathBuf::from("auxiliary/minisimd.rs"))],
        };
        assert_eq!(found, Ok(expected));
    }

    // The bug: a test that names a file which does not exist ran with a tree that lacks it, on both sides alike.
    #[test]
    fn a_path_that_is_not_a_file_or_not_quoted_keeps_the_skip() {
        assert!(layout(Path::new("/u/tests/ui/simd"), "#[path = \"../gone.rs\"] mod gone;", |_| false).is_err());
        assert!(layout(Path::new("/u/tests/ui/simd"), "// see ../other.rs", |_| { true }).is_err());
        assert!(layout(Path::new("/u/tests/ui/a"), "#[path = \"../../../../x.rs\"] mod x;", |_| true).is_err());
    }
}
