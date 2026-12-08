//! A run kept as a record, in a compact form: the build output under `build/` is not one.
//!
//! From a run's result lines it writes into a directory (`corpus/ui/results/<version>/`):
//! - `<slice>.differ.results`: every `differ` line, whole.
//! - `<slice>.skip.tsv`: every case not compared: case, mode, reason, detail.
//! - `<slice>.same.tsv`: every equal case: case, mode, then only the fields that are not the usual ones. Left out are
//!   the two times of the case (the table has their sums), and as usual `expectation=met`, `native-mode=check`,
//!   `back-end=none`, and `native=` and `ours=` when both are what the mode expects (`fail` for a mode ending in
//!   `-fail`, `pass` otherwise).
//!
//! The three files together hold one line per case of the run, in the run's order within each file.

use std::fs;
use std::path::Path;

use crate::rows::field;

/// The usual fields of an equal case, which its kept line leaves out.
const USUAL: &[&str] = &["expectation=met", "native-mode=check", "back-end=none"];

/// The kept `same.tsv` line of a `same` result line.
fn same_line(line: &str) -> String {
    let mode = field(line, "mode").unwrap_or("");
    let native = field(line, "native").unwrap_or("");
    let ours = field(line, "ours").unwrap_or("");
    let expected = if mode.ends_with("-fail") {
        "fail"
    } else {
        "pass"
    };
    let mut kept = vec![field(line, "case").unwrap_or("").to_string(), mode.to_string()];
    let both_as_expected = native == expected && ours == expected;
    if !both_as_expected {
        kept.push(format!("native={native}"));
        kept.push(format!("ours={ours}"));
    }
    let named = ["case=", "mode=", "native=", "ours=", "native-millis=", "ours-millis="];
    for part in line.split('\t').skip(1) {
        let already_kept = named.iter().any(|name| part.starts_with(name));
        if already_kept || USUAL.contains(&part) {
            continue;
        }
        kept.push(part.to_string());
    }
    kept.join("\t")
}

/// The kept `skip.tsv` line of a `skip` result line.
fn skip_line(line: &str) -> String {
    ["case", "mode", "why", "detail"].map(|name| field(line, name).unwrap_or("")).join("\t")
}

/// Writes the kept form of `results` for `slice` into `out` and returns how many cases it holds.
pub fn write(results: &str, slice: &str, out: &Path) -> Result<usize, String> {
    let mut differ = String::new();
    let mut skip = String::new();
    let mut same = String::new();
    let mut kept = 0;
    for line in results.lines() {
        let target = match line.split('\t').next() {
            Some("differ") => {
                differ.push_str(line);
                &mut differ
            }
            Some("skip") => {
                skip.push_str(&skip_line(line));
                &mut skip
            }
            Some("same") => {
                same.push_str(&same_line(line));
                &mut same
            }
            _ => return Err(format!("not a result line: {line}")),
        };
        target.push('\n');
        kept += 1;
    }
    fs::create_dir_all(out).map_err(|error| format!("{}: {error}", out.display()))?;
    for (suffix, text) in [("differ.results", differ), ("skip.tsv", skip), ("same.tsv", same)] {
        let path = out.join(format!("{slice}.{suffix}"));
        fs::write(&path, text).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::same_line;

    /// Catches a kept equal line that loses an unusual field or keeps the times, which change on every run.
    #[test]
    fn an_equal_line_keeps_only_what_is_unusual() {
        let line = "same\tcase=a/b#x\tmode=check-fail\tnative=fail\tours=fail\texpectation=met\tback-end=none\t\
                    native-mode=build\tnative-millis=12\tours-millis=40\tlibrary-path=replaced";
        assert_eq!(same_line(line), "a/b#x\tcheck-fail\tnative-mode=build\tlibrary-path=replaced");
    }

    /// Catches the sides being left out when one of them is not what the mode expects.
    #[test]
    fn an_unexpected_side_is_kept() {
        let line = "same\tcase=c\tmode=run-pass\tnative=fail\tours=fail\texpectation=unmet";
        assert_eq!(same_line(line), "c\trun-pass\tnative=fail\tours=fail\texpectation=unmet");
    }
}
