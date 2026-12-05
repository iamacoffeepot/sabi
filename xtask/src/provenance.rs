//! Patch provenance and structure verification (`cargo xtask check provenance`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::toml_lite::{self, Value};
use crate::upstreams::{self, Upstream};

/// Verifies every patch directory and sidecar under `patches/` against `upstreams.toml`.
pub fn check(root: &Path) -> Result<(), String> {
    let pinned = upstreams::load(root)?;
    let patches_dir = root.join("patches");
    if !patches_dir.is_dir() {
        return Err(format!("missing patches directory at {}", patches_dir.display()));
    }

    let mut failures = Vec::new();
    let mut patch_count = 0_usize;

    for upstream in pinned.values() {
        if let Upstream::Crate(entry) = upstream {
            let valid_sha = entry.checksum.len() == 64 && entry.checksum.bytes().all(|byte| byte.is_ascii_hexdigit());
            if entry.package.is_empty() || entry.version.is_empty() || !valid_sha {
                failures.push(format!(
                    "upstreams.toml [{}]: invalid crate pin (package={}, version={}, checksum={})",
                    entry.name, entry.package, entry.version, entry.checksum
                ));
            }
        }
    }

    for entry in read_sorted_dirs(&patches_dir)? {
        let upstream_name = entry
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("non-UTF-8 directory under {}", patches_dir.display()))?;

        if !pinned.contains_key(upstream_name) {
            failures
                .push(format!("patches/{upstream_name}: upstream `{upstream_name}` is not declared in upstreams.toml"));
            continue;
        }

        let checked = check_patch_dir(root, &entry, upstream_name, &mut failures)?;
        patch_count += checked;
    }

    if !failures.is_empty() {
        for failure in &failures {
            let _ = writeln!(io::stderr(), "FAIL provenance: {failure}");
        }
        return Err(format!("provenance check failed with {} error(s)", failures.len()));
    }

    let _ = writeln!(io::stdout(), "provenance ok patches={patch_count} upstreams={}", pinned.len());
    Ok(())
}

fn check_patch_dir(root: &Path, dir: &Path, upstream_name: &str, failures: &mut Vec<String>) -> Result<usize, String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|error| format!("cannot read {}: {error}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("cannot read entry in {}: {error}", dir.display()))?;
    entries.sort_by_key(fs::DirEntry::file_name);

    let mut patches = BTreeSet::new();
    let mut sidecars = BTreeSet::new();
    let mut seen_numbers = BTreeSet::new();

    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            failures.push(format!(
                "patches/{upstream_name}/{}: unexpected nested directory",
                entry.file_name().to_string_lossy()
            ));
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if let Some(stem) = file_name.strip_suffix(".patch") {
            patches.insert(stem.to_owned());
            if let Some(number) = valid_patch_number(stem) {
                if !seen_numbers.insert(number.to_owned()) {
                    failures.push(format!("patches/{upstream_name}/{file_name}: duplicate patch number {number}"));
                }
            } else {
                failures.push(format!("patches/{upstream_name}/{file_name}: name must match NNNN-<slug>.patch"));
            }
        } else if let Some(stem) = file_name.strip_suffix(".toml") {
            sidecars.insert(stem.to_owned());
        } else {
            failures.push(format!("patches/{upstream_name}/{file_name}: unexpected file type"));
        }
    }

    for stem in &patches {
        if !sidecars.contains(stem) {
            failures.push(format!("patches/{upstream_name}/{stem}.patch: missing matching .toml sidecar"));
            continue;
        }
        check_patch_pair(root, dir, upstream_name, stem, failures)?;
    }

    for stem in &sidecars {
        if !patches.contains(stem) {
            failures.push(format!("patches/{upstream_name}/{stem}.toml: orphan sidecar with no .patch"));
        }
    }

    Ok(patches.len())
}

fn check_patch_pair(
    root: &Path,
    dir: &Path,
    upstream_name: &str,
    stem: &str,
    failures: &mut Vec<String>,
) -> Result<(), String> {
    let patch_path = dir.join(format!("{stem}.patch"));
    let sidecar_path = dir.join(format!("{stem}.toml"));

    let patch_text =
        fs::read_to_string(&patch_path).map_err(|error| format!("cannot read {}: {error}", patch_path.display()))?;
    let sidecar_text = fs::read_to_string(&sidecar_path)
        .map_err(|error| format!("cannot read {}: {error}", sidecar_path.display()))?;

    let touched = touched_files(&patch_text);
    if touched.is_empty() {
        failures.push(format!("patches/{upstream_name}/{stem}.patch: touches no files"));
    }

    let sections = match toml_lite::parse(&sidecar_text) {
        Ok(parsed) => parsed,
        Err(error) => {
            failures.push(format!("patches/{upstream_name}/{stem}.toml: {error}"));
            return Ok(());
        }
    };

    let root_table = sections.get("");
    let mut declared_upstream = extract_declared_paths(root_table, "upstream", true);
    declared_upstream.extend(extract_declared_paths(root_table, "also", true));
    if declared_upstream.is_empty() {
        failures.push(format!("patches/{upstream_name}/{stem}.toml: missing `upstream` file declaration"));
    } else {
        for file in &touched {
            if !declared_upstream.contains(file) {
                failures.push(format!(
                    "patches/{upstream_name}/{stem}.patch: touches `{file}` which sidecar does not list"
                ));
            }
        }
    }

    // Verify any declared `filled_by` files exist once `programs/analyse` is present in the repo.
    if root.join("programs/analyse").is_dir() {
        for filled in extract_declared_paths(root_table, "filled_by", false) {
            let candidate = root.join(&filled);
            if !candidate.exists() {
                failures.push(format!("patches/{upstream_name}/{stem}.toml: filled_by `{filled}` does not exist"));
            }
        }
    }

    Ok(())
}

fn extract_declared_paths(
    table: Option<&BTreeMap<String, Value>>,
    key: &str,
    strip_upstream_prefix: bool,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(value) = table.and_then(|map| map.get(key)) else {
        return out;
    };
    let normalize = |raw: &str| {
        let without_prefix = if strip_upstream_prefix {
            strip_upstream_spec(raw)
        } else {
            raw
        };
        strip_line_range(without_prefix).to_owned()
    };
    match value {
        Value::Text(single) => {
            out.insert(normalize(single));
        }
        Value::List(items) => {
            for item in items {
                out.insert(normalize(item));
            }
        }
    }
    out
}

fn strip_upstream_spec(entry: &str) -> &str {
    match entry.split_once(':') {
        Some((head, rest)) if !head.contains('/') => rest,
        _ => entry,
    }
}

fn strip_line_range(entry: &str) -> &str {
    let Some((head, tail)) = entry.rsplit_once(':') else {
        return entry;
    };
    let is_range = !tail.is_empty() && tail.chars().all(|ch| ch.is_ascii_digit() || ch == '-');
    if is_range {
        head
    } else {
        entry
    }
}

fn touched_files(patch_text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in patch_text.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            if path != "/dev/null" && !path.is_empty() {
                out.insert(path.to_owned());
            }
        } else if let Some(rest) = line.strip_prefix("--- a/") {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            if path != "/dev/null" && !path.is_empty() {
                out.insert(path.to_owned());
            }
        }
    }
    out
}

fn valid_patch_number(stem: &str) -> Option<&str> {
    let (number, slug) = stem.split_once('-')?;
    let number_ok = number.len() == 4 && number.bytes().all(|byte| byte.is_ascii_digit());
    let slug_ok =
        !slug.is_empty() && slug.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if number_ok && slug_ok {
        Some(number)
    } else {
        None
    }
}

fn read_sorted_dirs(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(dir).map_err(|error| format!("cannot read {}: {error}", dir.display()))? {
        let path = entry.map_err(|error| format!("cannot read entry in {}: {error}", dir.display()))?.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    Ok(dirs)
}

#[cfg(test)]
mod tests {
    use super::{strip_line_range, touched_files, valid_patch_number};

    #[test]
    fn validates_patch_naming_and_extracts_touched_paths() {
        assert_eq!(valid_patch_number("0001-fix-thing"), Some("0001"));
        assert_eq!(valid_patch_number("001-short"), None);
        assert_eq!(valid_patch_number("0001-BadCase"), None);
        assert_eq!(strip_line_range("compiler/foo.rs:10-20"), "compiler/foo.rs");
        assert_eq!(strip_line_range("compiler/foo.rs"), "compiler/foo.rs");

        let diff = "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-old\n+new\n--- /dev/null\n+++ b/src/b.rs\n";
        let files: Vec<String> = touched_files(diff).into_iter().collect();
        assert_eq!(files, vec!["src/a.rs", "src/b.rs"]);
    }
}
