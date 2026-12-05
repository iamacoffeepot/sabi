//! The crate's diagnostics as native rustc would have printed them, when link said something.
//!
//! Native rustc ends a session with lines that count every diagnostic of the compilation
//! (`print_error_count` in `compiler/rustc_errors/src/lib.rs`). Analyse's `Diagnostics` ends with the
//! summary of its own session; link writes its items and no summary. So when link has items the
//! pipeline composes: analyse's items without their trailing summary, then link's, then a summary
//! counted over both (`contracts/README.md`, "`LinkResult`").
//!
//! An item is one line of rustc's JSON diagnostics. Only its top-level `message`, `code` and `level`
//! are read, by a reader that knows just enough JSON to skip a value.

/// The fields of one diagnostic line the summary depends on.
struct Item<'a> {
    message: &'a str,
    level: &'a str,
    /// The text of `code.code`, when the diagnostic has a code.
    code: Option<&'a str>,
}

/// Where a JSON string that starts at `start` (its opening quote) ends: the index after its closing quote.
fn string_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

/// Where the JSON value that starts at `start` ends. Strings are skipped whole, so a bracket inside one
/// is not counted.
fn value_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0_usize;
    let mut index = start;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                index = string_end(text, index)?;
                if depth == 0 {
                    return Some(index);
                }
                continue;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' | b',' if depth == 0 => return Some(index),
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
            _ => {}
        }
        index += 1;
    }
    Some(index)
}

/// The members of the JSON object `text`, each key with its value's text, in order.
fn members(text: &str) -> Option<Vec<(&str, &str)>> {
    let text = text.trim();
    let inner_start = text.strip_prefix('{').map(|_| 1)?;
    let mut found = Vec::new();
    let mut index = inner_start;
    let bytes = text.as_bytes();
    while index < bytes.len() && bytes[index] != b'}' {
        let key_end = string_end(text, index)?;
        let key = &text[index + 1..key_end - 1];
        let value_start = key_end + 1;
        let end = value_end(text, value_start)?;
        found.push((key, &text[value_start..end]));
        index = end;
        let at_comma = bytes.get(index) == Some(&b',');
        if at_comma {
            index += 1;
        }
    }
    Some(found)
}

/// The text between the quotes of a JSON string value, escapes left as they are.
fn quoted(value: &str) -> Option<&str> {
    value.strip_prefix('"')?.strip_suffix('"')
}

fn item(line: &str) -> Option<Item<'_>> {
    let fields = members(line)?;
    let field = |name: &str| fields.iter().find(|(key, _)| *key == name).map(|(_, value)| *value);
    let code_fields = field("code").filter(|value| value.starts_with('{')).and_then(members);
    let code = code_fields.iter().flatten().find(|(key, _)| *key == "code").and_then(|(_, value)| quoted(value));
    Some(Item { message: quoted(field("message")?)?, level: quoted(field("level")?)?, code })
}

/// Whether a line is one of the lines `print_error_count` writes at the end of a session.
fn is_summary(line: &str) -> bool {
    let Some(item) = item(line) else {
        return false;
    };
    let counts_warnings = item.message.ends_with(" warning emitted") || item.message.ends_with(" warnings emitted");
    let explains = item.message.starts_with("For more information about")
        || item.message.starts_with("Some errors have detailed explanations: ");
    match item.level {
        "error" => item.message.starts_with("aborting due to "),
        "warning" => counts_warnings,
        "failure-note" => explains,
        _ => false,
    }
}

/// One line in the form rustc's JSON emitter gives a diagnostic with no span and no children: a summary
/// line, or an error rustc reports about the whole crate. The message must need no JSON escape.
pub fn line(level: &str, message: &str) -> String {
    let rendered = match level {
        "failure-note" => format!("{message}\\n"),
        _ => format!("{level}: {message}\\n\\n"),
    };
    format!(
        "{{\"$message_type\":\"diagnostic\",\"message\":\"{message}\",\"code\":null,\"level\":\"{level}\",\"spans\":[],\"children\":[],\"rendered\":\"{rendered}\"}}"
    )
}

/// An error code rustc explains: `E` and four digits. Lint names share the `code` field and are not codes.
fn is_error_code(code: &str) -> bool {
    let digits = code.strip_prefix('E').unwrap_or("");
    digits.len() == 4 && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// The lines `print_error_count` would write for these items.
fn summary(items: &[String]) -> Vec<String> {
    let read: Vec<Item<'_>> = items.iter().filter_map(|line| item(line)).collect();
    let errors = read.iter().filter(|item| item.level == "error").count();
    let warnings = read.iter().filter(|item| item.level == "warning").count();
    let warned = match warnings {
        0 => String::new(),
        1 => "1 warning emitted".to_string(),
        count => format!("{count} warnings emitted"),
    };
    let aborted = match errors {
        0 => String::new(),
        1 => "aborting due to 1 previous error".to_string(),
        count => format!("aborting due to {count} previous errors"),
    };

    let mut lines = Vec::new();
    match (errors, warnings) {
        (0, 0) => return lines,
        (0, _) => lines.push(line("warning", &warned)),
        (_, 0) => lines.push(line("error", &aborted)),
        (_, _) => lines.push(line("error", &format!("{aborted}; {warned}"))),
    }

    let mut codes: Vec<&str> = read.iter().filter_map(|item| item.code).filter(|code| is_error_code(code)).collect();
    codes.sort_unstable();
    codes.dedup();
    match codes.as_slice() {
        [] => {}
        [only] => lines.push(line(
            "failure-note",
            &format!("For more information about this error, try `rustc --explain {only}`."),
        )),
        [first, ..] => {
            let shown = codes.len().min(9);
            let ending = if codes.len() > 9 {
                "..."
            } else {
                "."
            };
            let listed = codes[..shown].join(", ");
            lines.push(line("failure-note", &format!("Some errors have detailed explanations: {listed}{ending}")));
            lines.push(line(
                "failure-note",
                &format!("For more information about an error, try `rustc --explain {first}`."),
            ));
        }
    }
    lines
}

/// The crate's diagnostics: analyse's, then what came after analyse (link's items, or the pipeline's own
/// when it could not pack the crate). When nothing came after, analyse's session summary is the crate's
/// and nothing changes; otherwise the summary is counted again over both.
pub fn crate_diagnostics(analyse: &[String], after: &[String]) -> Vec<String> {
    if after.is_empty() {
        return analyse.to_vec();
    }
    let kept = analyse.len() - analyse.iter().rev().take_while(|line| is_summary(line)).count();
    let mut items: Vec<String> = analyse[..kept].iter().chain(after).cloned().collect();
    let ending = summary(&items);
    items.extend(ending);
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    // The four lines below are copied from corpus/reference/1.100.1 (warn_unused, fail_type_mismatch).
    const WARNED_THREE: &str = r#"{"$message_type":"diagnostic","message":"3 warnings emitted","code":null,"level":"warning","spans":[],"children":[],"rendered":"warning: 3 warnings emitted\n\n"}"#;
    const ABORTED_TWO: &str = r#"{"$message_type":"diagnostic","message":"aborting due to 2 previous errors","code":null,"level":"error","spans":[],"children":[],"rendered":"error: aborting due to 2 previous errors\n\n"}"#;
    const EXPLAIN_ONE: &str = r#"{"$message_type":"diagnostic","message":"For more information about this error, try `rustc --explain E0308`.","code":null,"level":"failure-note","spans":[],"children":[],"rendered":"For more information about this error, try `rustc --explain E0308`.\n"}"#;

    fn diagnostic(level: &str, message: &str, code: &str) -> String {
        let code = if code.is_empty() {
            "null".to_string()
        } else {
            format!("{{\"code\":\"{code}\",\"explanation\":null}}")
        };
        // A child with its own level and a brace inside a string: neither may be read as the item's own.
        format!(
            "{{\"$message_type\":\"diagnostic\",\"message\":\"{message}\",\"code\":{code},\"level\":\"{level}\",\"spans\":[{{\"text\":\"}} \\\"level\\\":\\\"error\\\"\"}}],\"children\":[{{\"message\":\"m\",\"code\":null,\"level\":\"help\",\"spans\":[],\"children\":[],\"rendered\":null}}],\"rendered\":\"x\"}}"
        )
    }

    /// Catches a summary line that differs from the one native rustc writes by a single character:
    /// the composed lines for two errors with one code, and for three warnings, are rustc's own.
    #[test]
    fn composed_summary_lines_are_rustcs_own() {
        let two_errors =
            [diagnostic("error", "mismatched types", "E0308"), diagnostic("error", "mismatched types", "E0308")];
        assert_eq!(summary(&two_errors), [ABORTED_TWO, EXPLAIN_ONE]);
        let three_warnings = [
            diagnostic("warning", "unused variable", "unused_variables"),
            diagnostic("warning", "unused import", "unused_imports"),
            diagnostic("warning", "never read", "dead_code"),
        ];
        assert_eq!(summary(&three_warnings), [WARNED_THREE]);
    }

    /// Catches analyse's own `3 warnings emitted` staying in front of a link error, and the final count
    /// leaving out one program's diagnostics.
    #[test]
    fn a_failed_link_is_counted_with_analyses_warnings() {
        let warnings: Vec<String> =
            (0..3).map(|_| diagnostic("warning", "unused variable", "unused_variables")).collect();
        let analyse: Vec<String> = warnings.iter().cloned().chain([WARNED_THREE.to_string()]).collect();
        let link = [diagnostic("error", "linking failed", "")];
        let composed = crate_diagnostics(&analyse, &link);
        assert_eq!(composed.len(), 5);
        assert_eq!(composed[..3], warnings[..]);
        assert_eq!(composed[3], link[0]);
        assert_eq!(composed[4], line("error", "aborting due to 1 previous error; 3 warnings emitted"));
    }

    /// Catches the diagnostics of a crate that linked cleanly being rewritten at all.
    #[test]
    fn a_silent_link_leaves_analyses_diagnostics_alone() {
        let analyse = [diagnostic("warning", "unused variable", "unused_variables"), WARNED_THREE.to_string()];
        assert_eq!(crate_diagnostics(&analyse, &[]), analyse);
    }

    /// Catches the wording for several codes, which differs from the wording for one, and a lint name
    /// being offered to `rustc --explain`.
    #[test]
    fn several_codes_are_listed_sorted_and_lint_names_are_not_codes() {
        let items = [
            diagnostic("error", "b", "E0382"),
            diagnostic("warning", "w", "dead_code"),
            diagnostic("error", "a", "E0308"),
            diagnostic("error", "a again", "E0308"),
        ];
        let lines = summary(&items);
        assert_eq!(lines[0], line("error", "aborting due to 3 previous errors; 1 warning emitted"));
        assert_eq!(lines[1], line("failure-note", "Some errors have detailed explanations: E0308, E0382."));
        assert_eq!(lines[2], line("failure-note", "For more information about an error, try `rustc --explain E0308`."));
    }

    /// Catches a diagnostic about warnings (not a summary) being stripped because it sits last.
    #[test]
    fn only_summary_lines_are_stripped() {
        let last = diagnostic("warning", "unused variable", "unused_variables");
        let analyse = [last.clone()];
        let link = [diagnostic("warning", "linker said something", "")];
        let composed = crate_diagnostics(&analyse, &link);
        assert_eq!(composed[0], last);
        assert_eq!(composed[2], line("warning", "2 warnings emitted"));
    }
}
