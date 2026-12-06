//! Counts the result lines of a run by cause.
//!
//! A cause is a row of the causes file: `id`, `class` (`real`, `cannot-apply` or `noise`), `owner`,
//! what a result line must contain, and a sentence, separated by tabs. What a line must contain is one
//! or more pieces of text joined by ` && `, each looked for anywhere in the line (so `kind=detail` or
//! `ours-says=error: cannot find`). The first row that matches a differing case is its cause; a case no
//! row matches is counted under `unclassified` with the kind and place of its difference, which is
//! where the next row of the causes file comes from.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt::Write;

struct Cause {
    id: String,
    class: String,
    owner: String,
    needles: Vec<String>,
    sentence: String,
}

fn parse_causes(text: &str) -> Result<Vec<Cause>, String> {
    let mut causes = Vec::new();
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let [id, class, owner, needles, sentence] = fields[..] else {
            return Err(format!(
                "causes line {}: expected 5 fields separated by tabs, found {}",
                number + 1,
                fields.len()
            ));
        };
        causes.push(Cause {
            id: id.to_string(),
            class: class.to_string(),
            owner: owner.to_string(),
            needles: needles.split(" && ").map(str::to_string).collect(),
            sentence: sentence.to_string(),
        });
    }
    Ok(causes)
}

fn value_of<'a>(line: &'a str, name: &str) -> &'a str {
    line.split('\t').find_map(|field| field.strip_prefix(name).and_then(|rest| rest.strip_prefix('='))).unwrap_or("")
}

/// The first row of the causes file with the same id as row `index`: rows that share an id are one cause,
/// counted together under the first row's sentence, so a cause matched by several patterns is one line.
fn first_row_of(causes: &[Cause], index: usize) -> usize {
    causes.iter().position(|cause| cause.id == causes[index].id).unwrap_or(index)
}

#[derive(Default)]
struct Row {
    count: usize,
    example: String,
}

/// The Markdown report of a run: the totals, the differences by cause, and what could not be compared.
#[allow(clippy::too_many_lines, reason = "ported whole from the frozen runner; split when it next changes")]
pub fn render(results: &str, causes: &str) -> Result<String, String> {
    let causes = parse_causes(causes)?;
    let mut same = 0;
    let mut same_but_unexpected = 0;
    let mut same_as_the_build = 0;
    let mut checked_natively = 0;
    let mut same_after_the_path = 0;
    let mut differing = 0;
    let mut at_the_limit = 0;
    let mut by_cause: BTreeMap<usize, Row> = BTreeMap::new();
    let mut unclassified: BTreeMap<String, Row> = BTreeMap::new();
    let mut skipped: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut back_ends: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_class: BTreeMap<String, usize> = BTreeMap::new();
    let mut runs: BTreeMap<String, usize> = BTreeMap::new();
    let mut native_millis: u64 = 0;
    let mut our_millis: u64 = 0;

    for line in results.lines() {
        let status = line.split('\t').next().unwrap_or("");
        let case = value_of(line, "case");
        native_millis += value_of(line, "native-millis").parse::<u64>().unwrap_or(0);
        if !value_of(line, "run").is_empty() {
            *runs.entry(value_of(line, "run").to_string()).or_default() += 1;
        }
        our_millis += value_of(line, "ours-millis").parse::<u64>().unwrap_or(0);
        match status {
            "same" => {
                same += 1;
                if value_of(line, "expectation") == "unmet" {
                    same_but_unexpected += 1;
                }
                match value_of(line, "native-mode") {
                    "build" => same_as_the_build += 1,
                    _ => checked_natively += 1,
                }
                if value_of(line, "library-path") == "replaced" {
                    same_after_the_path += 1;
                }
                *back_ends.entry(value_of(line, "back-end").to_string()).or_default() += 1;
            }
            "differ" => {
                differing += 1;
                let compile_timed_out = value_of(line, "ours") == "timeout";
                let run_timed_out = value_of(line, "ours-run") == "timeout";
                if compile_timed_out || run_timed_out {
                    at_the_limit += 1;
                }
                let matched = causes
                    .iter()
                    .position(|cause| cause.needles.iter().all(|needle| line.contains(needle.as_str())))
                    .map(|index| first_row_of(&causes, index));
                let class = matched.map_or("unclassified", |index| causes[index].class.as_str());
                *by_class.entry(class.to_string()).or_default() += 1;
                #[allow(clippy::option_if_let_else, reason = "both arms borrow a table mutably")]
                let row = if let Some(index) = matched {
                    by_cause.entry(index).or_default()
                } else {
                    let key = format!(
                        "native={} ours={} kind={} place={} run-differs-in={}",
                        value_of(line, "native"),
                        value_of(line, "ours"),
                        value_of(line, "kind"),
                        value_of(line, "place"),
                        value_of(line, "run-differs-in")
                    );
                    unclassified.entry(key).or_default()
                };
                row.count += 1;
                if row.example.is_empty() {
                    row.example = case.to_string();
                }
            }
            "skip" => {
                let details = skipped.entry(value_of(line, "why").to_string()).or_default();
                *details.entry(value_of(line, "detail").to_string()).or_default() += 1;
            }
            _ => {}
        }
    }

    let skipped_total: usize = skipped.values().flat_map(|details| details.values()).sum();
    let compared = same + differing;
    let mut out = String::new();
    let _ = writeln!(out, "| | Cases |\n|---|---|");
    let _ = writeln!(out, "| All cases (a test file, or one revision of it) | {} |", compared + skipped_total);
    let _ = writeln!(out, "| Compared | {compared} |");
    let _ = writeln!(out, "| Same outcome and the same diagnostic lines | {same} |");
    let _ = writeln!(out, "| Differ | {differing} |");
    let _ = writeln!(out, "| Not compared | {skipped_total} |");
    let class_text: Vec<String> = by_class.iter().map(|(class, count)| format!("{class} {count}")).collect();
    if !class_text.is_empty() {
        let _ =
            writeln!(out, "\nThe {differing} differing cases by the class of their cause: {}.", class_text.join(", "));
    }
    if at_the_limit > 0 {
        let _ = writeln!(
            out,
            "\n{at_the_limit} of the differing cases ended at the time limit on the programs' side (`ours=timeout` or `ours-run=timeout`): a slow host can make these, so run them again alone (`cargo xtask verify ui <slice> --list FILE --jobs 1`) before reading one as a difference of behaviour."
        );
    }
    if !runs.is_empty() {
        let run_text: Vec<String> = runs.iter().map(|(word, count)| format!("{word} {count}")).collect();
        let _ = writeln!(
            out,
            "\nThe compared cases by what running the two modules in Wasmtime gave (`same`: the same standard output, standard error \
             and exit status; `neither-built`: neither side compiled the test; `not-linked`: native rustc built it and the programs did not): {}.",
            run_text.join(", ")
        );
    }
    if native_millis + our_millis > 0 {
        let _ = writeln!(
            out,
            "\nOver the compared cases native rustc took {} seconds in all and the programs {} seconds (each case's wall time, cases side by side).",
            native_millis / 1000,
            our_millis / 1000
        );
    }
    let _ = writeln!(
        out,
        "\nOf the {same} equal cases, in {same_but_unexpected} native rustc itself did not do what the test's mode says \
         (the test assumes another target or flags this runner does not give); the two sides still agree on them."
    );
    // In the run slice native rustc always builds, so its build is the comparison and not a second try.
    let built_every_case = same > 0 && checked_natively == 0;
    if built_every_case {
        let _ =
            writeln!(out, "Native rustc built every case (it is not asked to check only), and both modules were run.");
    } else {
        let _ = writeln!(
            out,
            "In {same_as_the_build} of the equal cases the programs said more than native rustc's check (`--emit=metadata`) and exactly \
             what its full build says: analyse always lowers, so it also reports what only code generation finds."
        );
    }
    let _ = writeln!(
        out,
        "In {same_after_the_path} of the equal cases native rustc named a standard library source file by where the toolchain \
         is installed on this host, and the programs by the path the library records (`/rustc/<commit>/...`). That prefix \
         is replaced in native rustc's lines before comparing; nothing else is rewritten."
    );
    let back_end_text: Vec<String> = back_ends.iter().map(|(word, count)| format!("{word} {count}")).collect();
    let _ = writeln!(
        out,
        "How `wasm-rustc-pipe` ended the equal cases (`analysed`: accepted, nothing emitted or linked; `stopped`: rustc printed what an option asked for; `none`: refused): {}.",
        back_end_text.join(", ")
    );

    let _ = writeln!(out, "\n## Differences by cause\n");
    let _ = writeln!(out, "| Cause | Class | Owner | Cases | Example | What |\n|---|---|---|---|---|---|");
    let mut rows: Vec<(&Cause, &Row)> = by_cause.iter().map(|(index, row)| (&causes[*index], row)).collect();
    rows.sort_by_key(|(_, row)| Reverse(row.count));
    for (cause, row) in rows {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | `{}` | {} |",
            cause.id, cause.class, cause.owner, row.count, row.example, cause.sentence
        );
    }
    for (key, row) in &unclassified {
        let _ = writeln!(out, "| unclassified | ? | ? | {} | `{}` | {key} |", row.count, row.example);
    }

    let _ = writeln!(out, "\n## Not compared, by reason\n");
    let _ = writeln!(out, "| Reason | Cases | Most frequent detail |\n|---|---|---|");
    let mut reasons: Vec<(&String, &BTreeMap<String, usize>)> = skipped.iter().collect();
    reasons.sort_by_key(|(_, details)| Reverse(details.values().sum::<usize>()));
    for (reason, details) in reasons {
        let mut frequent: Vec<(&String, &usize)> = details.iter().collect();
        frequent.sort_by_key(|(_, count)| Reverse(**count));
        let shown: Vec<String> = frequent.iter().take(4).map(|(detail, count)| format!("`{detail}` {count}")).collect();
        let _ = writeln!(out, "| {reason} | {} | {} |", details.values().sum::<usize>(), shown.join(", "));
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    /// Catches a differing case being dropped from the table when no cause matches it, which would make
    /// the totals look better than the run was.
    #[test]
    fn every_differing_case_is_counted_once() {
        let results = "same\tcase=a\texpectation=met\tback-end=none\n\
                       differ\tcase=b\tnative=fail\tours=fail\tkind=detail\tplace=spans.text\n\
                       differ\tcase=c\tnative=fail\tours=pass\tkind=missing\tplace=\n\
                       skip\tcase=d\twhy=needs-threads\tdetail=needs-threads\n";
        let causes =
            "library-text\treal\tanalyse-lower\tkind=detail && place=spans.text\tLibrary source is not quoted.\n";
        let report = render(results, causes).unwrap();
        assert!(report.contains("| library-text | real | analyse-lower | 1 | `b` |"));
        assert!(report.contains(
            "| unclassified | ? | ? | 1 | `c` | native=fail ours=pass kind=missing place= run-differs-in= |"
        ));
        assert!(report.contains("| Differ | 2 |") && report.contains("| needs-threads | 1 |"));
    }

    /// Catches a case stopped by the time limit being read as a difference of behaviour: the table must say
    /// how many differ only because the programs' compile or run was stopped.
    #[test]
    fn cases_stopped_by_the_limit_are_counted() {
        let results = "differ\tcase=a\tours=timeout\n\
                       differ\tcase=b\tours=pass\tours-run=timeout\n\
                       differ\tcase=c\tours=fail\tours-run=exit-1\n";
        let report = render(results, "").unwrap();
        assert!(report.contains("\n2 of the differing cases ended at the time limit"));
    }

    #[test]
    fn rows_that_share_an_id_are_one_cause() {
        let results = "differ\tcase=b\tkind=x\n\
                       differ\tcase=c\tkind=y\n";
        let causes = "merged\treal\tbackend\tcase=b\tFirst sentence.\n\
                      merged\treal\tbackend\tcase=c\tSecond sentence.\n";
        let report = render(results, causes).unwrap();
        assert!(report.contains("| merged | real | backend | 2 | `b` | First sentence. |"), "{report}");
        assert!(!report.contains("Second sentence."), "{report}");
    }
}
