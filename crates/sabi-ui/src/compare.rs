//! Compares what the two sides said about one case, and describes a difference so that cases with one
//! cause can be counted together.
//!
//! Equal means equal: the same outcome and the same diagnostic lines, byte for byte, in the same order.
//! Nothing is normalised. The description of a difference is only for grouping.

use crate::json::{self, Json};

/// How the diagnostics of the two sides differ, by the first thing that tells them apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// `detail`: the same diagnostics in the same order, one differs inside. `order`: the same
    /// diagnostics in another order. `missing`: native said something ours did not. `extra`: ours said
    /// something native did not. `both`: each said something the other did not. `none`: the lines are
    /// equal and only the outcome differs.
    pub kind: &'static str,
    /// For `detail`, the path of JSON fields to the first difference.
    pub place: String,
    /// For `detail`, what each side has at that place: native rustc first, then the programs.
    pub values: Option<(String, String)>,
    /// The first diagnostic of native rustc's that explains the difference, as `level[code]: message`.
    pub native: String,
    /// The same for the programs.
    pub ours: String,
}

/// `level[code]: message` of a diagnostic line, or the line itself when it is not a diagnostic.
pub fn signature(line: &str) -> String {
    let Some(value) = json::parse(line) else {
        return format!("text: {line}");
    };
    let level = value.field("level").and_then(Json::as_text).unwrap_or("?");
    let message = value.field("message").and_then(Json::as_text).unwrap_or("?");
    let code = value.field("code").and_then(|code| code.field("code")).and_then(Json::as_text);
    code.map_or_else(|| format!("{level}: {message}"), |code| format!("{level}[{code}]: {message}"))
}

/// The signatures of `from` that `other` lacks, counting repeats.
fn lacking(from: &[String], other: &[String]) -> Vec<String> {
    let mut remaining = other.to_vec();
    let mut lacking = Vec::new();
    for signature in from {
        match remaining.iter().position(|candidate| candidate == signature) {
            Some(position) => {
                remaining.swap_remove(position);
            }
            None => lacking.push(signature.clone()),
        }
    }
    lacking
}

/// Nothing when the two lists of lines are equal, else the description of how they differ.
pub fn diagnostics(native: &[String], ours: &[String]) -> Option<Difference> {
    if native == ours {
        return None;
    }
    let native_signatures: Vec<String> = native.iter().map(|line| signature(line)).collect();
    let our_signatures: Vec<String> = ours.iter().map(|line| signature(line)).collect();
    let missing = lacking(&native_signatures, &our_signatures);
    let extra = lacking(&our_signatures, &native_signatures);
    let first = |signatures: &[String]| signatures.first().cloned().unwrap_or_default();

    let difference = match (missing.is_empty(), extra.is_empty()) {
        (false, false) => Difference {
            kind: "both",
            place: String::new(),
            values: None,
            native: first(&missing),
            ours: first(&extra),
        },
        (false, true) => Difference {
            kind: "missing",
            place: String::new(),
            values: None,
            native: first(&missing),
            ours: String::new(),
        },
        (true, false) => {
            Difference { kind: "extra", place: String::new(), values: None, native: String::new(), ours: first(&extra) }
        }
        (true, true) if native_signatures != our_signatures => {
            let position =
                native_signatures.iter().zip(&our_signatures).position(|(left, right)| left != right).unwrap_or(0);
            Difference {
                kind: "order",
                place: String::new(),
                values: None,
                native: native_signatures[position].clone(),
                ours: our_signatures[position].clone(),
            }
        }
        (true, true) => {
            let position = native.iter().zip(ours).position(|(left, right)| left != right).unwrap_or(0);
            let (place, values) = match (json::parse(&native[position]), json::parse(&ours[position])) {
                (Some(left), Some(right)) => (
                    json::first_difference(&left, &right).unwrap_or_default(),
                    json::values_at_first_difference(&left, &right),
                ),
                _ => ("text".to_string(), None),
            };
            Difference {
                kind: "detail",
                place,
                values,
                native: native_signatures[position].clone(),
                ours: our_signatures[position].clone(),
            }
        }
    };
    Some(difference)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    fn line(level: &str, message: &str, file: &str) -> String {
        format!(r#"{{"message":"{message}","code":null,"level":"{level}","spans":[{{"file_name":"{file}"}}]}}"#)
    }

    /// Catches a difference inside one diagnostic being counted as a missing and an extra diagnostic,
    /// which would hide that the two sides agree on what is wrong.
    #[test]
    fn a_difference_inside_a_diagnostic_is_a_detail_with_its_place() {
        let native = vec![line("error", "mismatched types", "/host/core.rs")];
        let ours = vec![line("error", "mismatched types", "/rustc/core.rs")];
        let difference = diagnostics(&native, &ours).unwrap();
        assert_eq!((difference.kind, difference.place.as_str()), ("detail", "spans.file_name"));
        assert_eq!(diagnostics(&native, &native), None);
    }

    /// Catches a diagnostic only one side printed being reported under the other side's name.
    #[test]
    fn what_each_side_lacks_is_named() {
        let native = vec![line("error", "a", "f"), line("warning", "b", "f")];
        let ours = vec![line("error", "a", "f"), line("error", "c", "f")];
        let difference = diagnostics(&native, &ours).unwrap();
        assert_eq!(difference.kind, "both");
        assert_eq!((difference.native.as_str(), difference.ours.as_str()), ("warning: b", "error: c"));
        let swapped = diagnostics(&[native[1].clone(), native[0].clone()], &native).unwrap();
        assert_eq!(swapped.kind, "order");
    }
}
