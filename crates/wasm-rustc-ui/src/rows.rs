//! Whether a run's result lines are one for every listed case and nothing else.
//!
//! Every listed test file owes at least one row (one for each revision). A file the run printed nothing about is
//! missing; a case id with two rows, a row whose first word is not `same`, `differ` or `skip`, and a case the runner
//! could not put to either side (`why=runner-error`: a tool or the disk, never the test) each make the run unfit to
//! keep or to compare.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

/// The value of one `name=value` field of a result line, or `None` when the line has no such field.
pub fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split('\t').skip(1).find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
}

/// The test file a case id belongs to: the id without its revision.
pub fn file_of(case: &str) -> &str {
    case.split_once('#').map_or(case, |(file, _)| file)
}

/// What `check` found.
pub struct Report {
    pub listed: usize,
    pub rows: usize,
    pub missing: Vec<String>,
    pub repeated: Vec<String>,
    /// Row numbers (from 1) whose first word is not one of the three.
    pub other_shape: Vec<usize>,
    pub runner_errors: Vec<String>,
    /// Equal cases where both sides failed a test that expects success (`expectation=unmet`): counted, not wrong.
    pub same_but_unmet: usize,
}

impl Report {
    /// Whether the run may be kept and compared.
    pub fn is_whole(&self) -> bool {
        let nothing_missing = self.missing.is_empty();
        let nothing_repeated = self.repeated.is_empty();
        let every_row_shaped = self.other_shape.is_empty();
        let runner_ran_all = self.runner_errors.is_empty();
        nothing_missing && nothing_repeated && every_row_shaped && runner_ran_all
    }

    /// One summary line, status first, then one line per case that is wrong.
    pub fn lines(&self) -> String {
        let status = if self.is_whole() {
            "whole"
        } else {
            "broken"
        };
        let mut out = format!(
            "{status} listed={} rows={} missing={} repeated={} other-shape={} runner-errors={} same-but-unmet={}\n",
            self.listed,
            self.rows,
            self.missing.len(),
            self.repeated.len(),
            self.other_shape.len(),
            self.runner_errors.len(),
            self.same_but_unmet,
        );
        for case in &self.missing {
            let _ = writeln!(out, "missing case={case}");
        }
        for case in &self.repeated {
            let _ = writeln!(out, "repeated case={case}");
        }
        for row in &self.other_shape {
            let _ = writeln!(out, "other-shape row={row}");
        }
        for case in &self.runner_errors {
            let _ = writeln!(out, "runner-error case={case}");
        }
        out
    }
}

/// Checks `results` (the lines of `wasm-rustc-ui run`) against `list` (the test files given to it, `.rs` included).
pub fn check(list: &str, results: &str) -> Report {
    let listed: BTreeSet<&str> =
        list.lines().map(str::trim).filter(|line| !line.is_empty()).map(|line| line.trim_end_matches(".rs")).collect();
    let mut rows_of: BTreeMap<&str, usize> = BTreeMap::new();
    let mut other_shape = Vec::new();
    let mut runner_errors = Vec::new();
    let mut same_but_unmet = 0;
    let mut rows = 0;
    for (index, line) in results.lines().enumerate() {
        rows += 1;
        let status = line.split('\t').next().unwrap_or("");
        if !["same", "differ", "skip"].contains(&status) {
            other_shape.push(index + 1);
            continue;
        }
        let case = field(line, "case").unwrap_or("");
        *rows_of.entry(case).or_default() += 1;
        if field(line, "why") == Some("runner-error") {
            runner_errors.push(case.to_string());
        }
        let unmet = field(line, "expectation") == Some("unmet");
        if status == "same" && unmet {
            same_but_unmet += 1;
        }
    }
    let files_with_rows: BTreeSet<&str> = rows_of.keys().map(|case| file_of(case)).collect();
    let missing =
        listed.iter().filter(|file| !files_with_rows.contains(*file)).map(|file| (*file).to_string()).collect();
    let repeated = rows_of.iter().filter(|(_, count)| **count > 1).map(|(case, _)| (*case).to_string()).collect();
    Report { listed: listed.len(), rows, missing, repeated, other_shape, runner_errors, same_but_unmet }
}

#[cfg(test)]
mod tests {
    use super::check;

    /// Catches a revision's row (`a#x`) not counting for its file, which would make every revised test missing.
    #[test]
    fn a_revision_row_answers_for_its_file() {
        let report = check("a.rs\nb.rs\n", "same\tcase=a#x\tmode=check-pass\nskip\tcase=b\twhy=not-front-end\n");
        assert!(report.is_whole(), "{}", report.lines());
    }

    /// Catches a run that silently drops a file, repeats a case, prints a stray line or hides a runner error.
    #[test]
    fn every_way_a_run_is_broken_is_named() {
        let results = "same\tcase=a\nsame\tcase=a\nnoise\nskip\tcase=c\twhy=runner-error\n";
        let report = check("a.rs\nb.rs\nc.rs\n", results);
        assert_eq!(report.missing, ["b"]);
        assert_eq!(report.repeated, ["a"]);
        assert_eq!(report.other_shape, [3]);
        assert_eq!(report.runner_errors, ["c"]);
        assert!(!report.is_whole());
    }
}
