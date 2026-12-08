//! Finds the test files under a `tests/ui` directory and chooses a slice of them evenly across its
//! top-level directories.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::plan;

/// Every test file under `root`, as paths relative to it with `/`, sorted. A directory named
/// `auxiliary` holds files other tests use and no tests.
pub fn test_files(root: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    let mut pending = vec![String::new()];
    while let Some(relative) = pending.pop() {
        let directory = root.join(&relative);
        let entries = fs::read_dir(&directory).map_err(|error| format!("{}: {error}", directory.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = if relative.is_empty() {
                name.clone()
            } else {
                format!("{relative}/{name}")
            };
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            if kind.is_dir() {
                if name != "auxiliary" {
                    pending.push(path);
                }
            } else if Path::new(&name).extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// The text of a test file. A few tests are not UTF-8 on purpose; their directives still are.
pub fn read_text(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// FNV-1a over the path: a fixed order inside a directory that does not follow the alphabet, so the
/// tests chosen from a directory are not all its `a...` files.
fn spread(path: &str) -> u64 {
    path.bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3))
}

fn top_level_directory(path: &str) -> &str {
    path.split_once('/').map_or(".", |(directory, _)| directory)
}

/// Chooses `count` test files of a slice: one from every top-level directory in turn, then a second
/// from each, and so on. A file belongs to the slice when a case of it has a mode the slice takes
/// (checked and not built for the front end, `run-pass` for the run slice), whether or not the case can
/// then be compared: what cannot apply is part of the result.
pub fn evenly(root: &Path, count: usize, slice: plan::Slice) -> Result<Vec<String>, String> {
    let mut by_directory: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in test_files(root)? {
        let text = read_text(&root.join(&path))?;
        let file_name = path.rsplit('/').next().unwrap_or(&path);
        let belongs = plan::cases(file_name, &text, slice, &|_| None).iter().any(|case| slice.takes(case.mode));
        if belongs {
            by_directory.entry(top_level_directory(&path).to_string()).or_default().push(path);
        }
    }
    for paths in by_directory.values_mut() {
        paths.sort_by_key(|path| Reverse(spread(path)));
    }
    let mut chosen = Vec::new();
    while chosen.len() < count {
        let before = chosen.len();
        for paths in by_directory.values_mut() {
            if chosen.len() == count {
                break;
            }
            if let Some(path) = paths.pop() {
                chosen.push(path);
            }
        }
        if chosen.len() == before {
            break;
        }
    }
    chosen.sort();
    Ok(chosen)
}
