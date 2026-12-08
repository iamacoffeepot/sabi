//! Two kept runs of one slice joined by case id: what moved between them.
//!
//! `before` is the record (`corpus/ui/results/<version>/`, or an older run's), `after` the run being judged. Each
//! case falls in one transition. Four of them are regressions, which `cargo xtask verify ui` fails on once a
//! record exists: an equal case that now differs (`new-difference`), a compared case that is now skipped
//! (`newly-skipped`), a recorded case of a listed file that has no row now (`missing`), and a case the runner could
//! not run (`runner-error`). A new difference whose programs' side was only stopped by the time limit
//! (`ours=timeout` or `ours-run=timeout`) is `unsettled`: reported, never failed on, since a busy host makes it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::path::Path;

use crate::rows::{field, file_of};

/// How a case ended in one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Same,
    /// What the line says about the difference: `kind=... native=... ours=...`.
    Differ(String),
    /// The reason it was not compared.
    Skip(String),
}

impl Status {
    fn word(&self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Differ(_) => "differ",
            Self::Skip(_) => "skip",
        }
    }

    fn detail(&self) -> &str {
        match self {
            Self::Same => "",
            Self::Differ(detail) | Self::Skip(detail) => detail,
        }
    }
}

/// One kept run: every case id with how it ended.
pub struct Kept {
    pub cases: BTreeMap<String, Status>,
}

impl Kept {
    /// Reads `<slice>.same.tsv`, `<slice>.differ.results` and `<slice>.skip.tsv` from `directory`.
    pub fn read(directory: &Path, slice: &str) -> Result<Self, String> {
        let read = |suffix: &str| {
            let path = directory.join(format!("{slice}.{suffix}"));
            fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))
        };
        let mut cases = BTreeMap::new();
        for line in read("same.tsv")?.lines() {
            let case = line.split('\t').next().unwrap_or("");
            cases.insert(case.to_string(), Status::Same);
        }
        for line in read("skip.tsv")?.lines() {
            let mut parts = line.split('\t');
            let case = parts.next().unwrap_or("");
            let why = parts.nth(1).unwrap_or("");
            cases.insert(case.to_string(), Status::Skip(why.to_string()));
        }
        for line in read("differ.results")?.lines() {
            let case = field(line, "case").unwrap_or("");
            let said = ["kind", "native", "ours", "run", "native-run", "ours-run", "why"]
                .iter()
                .filter_map(|name| field(line, name).map(|value| format!("{name}={value}")))
                .collect::<Vec<_>>()
                .join(" ");
            cases.insert(case.to_string(), Status::Differ(said));
        }
        Ok(Self { cases })
    }
}

/// Where a case went between two runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Transition {
    NewDifference,
    NewlySkipped,
    Missing,
    RunnerError,
    Unsettled,
    Fixed,
    NewlyComparedSame,
    NewlyComparedDiffers,
    StillDiffers,
    SkippedForAnotherReason,
    NewCase,
    Same,
    StillSkipped,
    NotRun,
}

impl Transition {
    pub fn word(self) -> &'static str {
        match self {
            Self::NewDifference => "new-difference",
            Self::NewlySkipped => "newly-skipped",
            Self::Missing => "missing",
            Self::RunnerError => "runner-error",
            Self::Unsettled => "unsettled",
            Self::Fixed => "fixed",
            Self::NewlyComparedSame => "newly-compared-same",
            Self::NewlyComparedDiffers => "newly-compared-differs",
            Self::StillDiffers => "still-differs",
            Self::SkippedForAnotherReason => "skipped-for-another-reason",
            Self::NewCase => "new-case",
            Self::Same => "same",
            Self::StillSkipped => "still-skipped",
            Self::NotRun => "not-run",
        }
    }

    /// Whether `verify ui` fails on it once a record exists.
    pub fn is_regression(self) -> bool {
        matches!(self, Self::NewDifference | Self::NewlySkipped | Self::Missing | Self::RunnerError)
    }

    /// What it means, for the table.
    fn meaning(self) -> &'static str {
        match self {
            Self::NewDifference => "equal before, differs now",
            Self::NewlySkipped => "compared before, not compared now",
            Self::Missing => "recorded before, no row now",
            Self::RunnerError => "the runner could not run it now",
            Self::Unsettled => {
                "equal before, differs now only because the programs' side was stopped by the time limit"
            }
            Self::Fixed => "differed before, equal now",
            Self::NewlyComparedSame => "not compared before, equal now",
            Self::NewlyComparedDiffers => "not compared before, differs now",
            Self::StillDiffers => "differed before and differs now",
            Self::SkippedForAnotherReason => "not compared before or now, for another reason now",
            Self::NewCase => "no row before",
            Self::Same => "equal before and now",
            Self::StillSkipped => "not compared before or now, for the same reason",
            Self::NotRun => "recorded before, its file not in this run's list",
        }
    }

    /// Whether every case of it is printed by id: the moves; the steady states are only counted.
    fn names_its_cases(self) -> bool {
        !matches!(self, Self::Same | Self::StillSkipped | Self::NotRun | Self::StillDiffers)
    }
}

fn stopped_by_the_limit(detail: &str) -> bool {
    detail.split(' ').any(|word| word == "ours=timeout" || word == "ours-run=timeout")
}

fn transition(before: Option<&Status>, after: Option<&Status>, listed: bool) -> Transition {
    match (before, after) {
        (Some(_), None) if listed => Transition::Missing,
        (Some(_) | None, None) => Transition::NotRun,
        (_, Some(Status::Skip(why))) if why == "runner-error" => Transition::RunnerError,
        (None, Some(_)) => Transition::NewCase,
        (Some(Status::Same), Some(Status::Same)) => Transition::Same,
        (Some(Status::Same), Some(Status::Differ(detail))) if stopped_by_the_limit(detail) => Transition::Unsettled,
        (Some(Status::Same), Some(Status::Differ(_))) => Transition::NewDifference,
        (Some(Status::Same | Status::Differ(_)), Some(Status::Skip(_))) => Transition::NewlySkipped,
        (Some(Status::Differ(_)), Some(Status::Same)) => Transition::Fixed,
        (Some(Status::Differ(_)), Some(Status::Differ(_))) => Transition::StillDiffers,
        (Some(Status::Skip(_)), Some(Status::Same)) => Transition::NewlyComparedSame,
        (Some(Status::Skip(_)), Some(Status::Differ(_))) => Transition::NewlyComparedDiffers,
        (Some(Status::Skip(was)), Some(Status::Skip(is))) if was == is => Transition::StillSkipped,
        (Some(Status::Skip(_)), Some(Status::Skip(_))) => Transition::SkippedForAnotherReason,
    }
}

/// One case that moved.
pub struct Moved {
    pub transition: Transition,
    pub case: String,
    pub before: String,
    pub after: String,
}

/// The join of two runs.
pub struct Joined {
    pub counts: BTreeMap<Transition, usize>,
    pub moved: Vec<Moved>,
    pub before_counts: [usize; 3],
    pub after_counts: [usize; 3],
}

fn counts_of<'a>(statuses: impl Iterator<Item = &'a Status>) -> [usize; 3] {
    let mut counts = [0; 3];
    for status in statuses {
        let slot = match status {
            Status::Same => 0,
            Status::Differ(_) => 1,
            Status::Skip(_) => 2,
        };
        counts[slot] += 1;
    }
    counts
}

/// Joins `before` and `after` by case id. With `list` (the test files of the `after` run), a recorded case whose
/// file is not listed was not run, never missing; without it every recorded case is expected.
pub fn join(before: &Kept, after: &Kept, list: Option<&str>) -> Joined {
    let listed: Option<BTreeSet<&str>> =
        list.map(|text| text.lines().map(str::trim).map(|line| line.trim_end_matches(".rs")).collect());
    let ids: BTreeSet<&String> = before.cases.keys().chain(after.cases.keys()).collect();
    let mut counts = BTreeMap::new();
    let mut moved = Vec::new();
    for case in ids {
        let was = before.cases.get(case);
        let is = after.cases.get(case);
        let in_the_list = listed.as_ref().is_none_or(|files| files.contains(file_of(case)));
        let transition = transition(was, is, in_the_list);
        *counts.entry(transition).or_default() += 1;
        if transition.names_its_cases() {
            let describe = |status: Option<&Status>| {
                status.map_or_else(
                    || "none".to_string(),
                    |status| format!("{} {}", status.word(), status.detail()).trim().to_string(),
                )
            };
            moved.push(Moved { transition, case: case.clone(), before: describe(was), after: describe(is) });
        }
    }
    moved.sort_by(|left, right| (left.transition, &left.case).cmp(&(right.transition, &right.case)));
    let after_listed =
        after.cases.iter().filter(|(case, _)| listed.as_ref().is_none_or(|files| files.contains(file_of(case))));
    Joined {
        counts,
        moved,
        before_counts: counts_of(before.cases.values()),
        after_counts: counts_of(after_listed.map(|(_, status)| status)),
    }
}

impl Joined {
    pub fn regressions(&self) -> usize {
        self.counts.iter().filter(|(transition, _)| transition.is_regression()).map(|(_, count)| count).sum()
    }

    /// Markdown: the totals of each side, the count of each transition, then one status-first line per case that
    /// moved, and last a `joined` line.
    pub fn render(&self) -> String {
        let mut out = String::new();
        let [before_same, before_differ, before_skip] = self.before_counts;
        let [after_same, after_differ, after_skip] = self.after_counts;
        out.push_str("| Run | Equal | Differ | Not compared |\n|---|---|---|---|\n");
        let _ = writeln!(out, "| before | {before_same} | {before_differ} | {before_skip} |");
        let _ = writeln!(out, "| after | {after_same} | {after_differ} | {after_skip} |");
        out.push_str("\n| Transition | Cases | Meaning |\n|---|---|---|\n");
        for (transition, count) in &self.counts {
            let marker = if transition.is_regression() {
                " (regression)"
            } else {
                ""
            };
            let _ = writeln!(out, "| `{}`{marker} | {count} | {} |", transition.word(), transition.meaning());
        }
        out.push_str("\n```text\n");
        for moved in &self.moved {
            let _ = writeln!(
                out,
                "{} case={}\tbefore={}\tafter={}",
                moved.transition.word(),
                moved.case,
                moved.before,
                moved.after
            );
        }
        out.push_str("```\n\n");
        let _ = writeln!(out, "joined regressions={}", self.regressions());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{Kept, Status, Transition, join};
    use std::collections::BTreeMap;

    fn kept(cases: &[(&str, Status)]) -> Kept {
        Kept {
            cases: cases.iter().map(|(case, status)| ((*case).to_string(), status.clone())).collect::<BTreeMap<_, _>>(),
        }
    }

    /// Catches a regression filed as a steady state, a timeout failing the gate, or a file outside a partial run's
    /// list counted as missing.
    #[test]
    fn each_move_lands_in_its_transition() {
        let differ = |detail: &str| Status::Differ(detail.to_string());
        let before = kept(&[
            ("a", Status::Same),
            ("b", Status::Same),
            ("c", differ("kind=extra")),
            ("d", Status::Same),
            ("e", Status::Same),
            ("f", Status::Same),
            ("g", Status::Skip("needs-llvm".to_string())),
        ]);
        let after = kept(&[
            ("a", Status::Same),
            ("b", differ("kind=extra native=pass ours=fail")),
            ("c", Status::Same),
            ("d", differ("kind=none native=pass ours=timeout")),
            ("g", differ("kind=missing")),
            ("h", Status::Same),
        ]);
        let joined = join(&before, &after, Some("a.rs\nb.rs\nc.rs\nd.rs\ne.rs\ng.rs\nh.rs\n"));
        let moved: Vec<(Transition, &str)> =
            joined.moved.iter().map(|moved| (moved.transition, moved.case.as_str())).collect();
        assert_eq!(
            moved,
            [
                (Transition::NewDifference, "b"),
                (Transition::Missing, "e"),
                (Transition::Unsettled, "d"),
                (Transition::Fixed, "c"),
                (Transition::NewlyComparedDiffers, "g"),
                (Transition::NewCase, "h"),
            ]
        );
        assert_eq!(joined.regressions(), 2);
        assert_eq!(joined.counts.get(&Transition::NotRun), Some(&1));
    }
}
