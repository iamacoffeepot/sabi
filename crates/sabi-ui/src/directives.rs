//! The header directives of a `tests/ui` file: lines that start with `//@`.
//!
//! The vocabulary is compiletest's (`src/tools/compiletest/src/directives/` in the pinned source). This
//! module only reads the lines; `plan.rs` decides what each one means for a comparison.

/// One `//@ [revision] name: value` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directive {
    /// The revision the line is limited to, when it has a `[name]` in front.
    pub revision: Option<String>,
    pub name: String,
    pub value: String,
}

fn is_name_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '-' || character == '_'
}

/// Reads every directive line of a test's text, in order. A line limited to several revisions
/// (`//@[a,b] name`) gives one directive per revision.
pub fn parse(text: &str) -> Vec<Directive> {
    let mut directives = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("//@") else {
            continue;
        };
        let rest = rest.trim_start();
        let (revisions, rest) = match rest.strip_prefix('[').and_then(|inner| inner.split_once(']')) {
            Some((names, after)) => (names.split(',').map(|name| Some(name.trim().to_string())).collect(), after),
            None => (vec![None], rest),
        };
        let rest = rest.trim_start();
        let name_end = rest.find(|character| !is_name_character(character)).unwrap_or(rest.len());
        let name = &rest[..name_end];
        if name.is_empty() {
            continue;
        }
        let value = rest[name_end..].trim_start().trim_start_matches(':').trim();
        for revision in revisions {
            directives.push(Directive { revision, name: name.to_string(), value: value.to_string() });
        }
    }
    directives
}

/// The names after `//@ revisions:`, or one unnamed revision for a test that has none.
pub fn revisions(directives: &[Directive]) -> Vec<Option<String>> {
    let mut names = Vec::new();
    for directive in directives {
        if directive.name == "revisions" {
            names.extend(directive.value.split_whitespace().map(|name| Some(name.to_string())));
        }
    }
    if names.is_empty() {
        names.push(None);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches a revision-scoped line being read as a plain one (the mode of one revision would then
    /// become the mode of all), and a value losing its text after the first space.
    #[test]
    fn a_revision_limits_its_line_and_the_value_is_kept_whole() {
        let text = "//@ revisions: old new\n//@[new] compile-flags: -Znext-solver --cfg x\n//@ [old]check-pass\nfn main() {}\n";
        let directives = parse(text);
        assert_eq!(revisions(&directives), [Some("old".to_string()), Some("new".to_string())]);
        assert_eq!(directives[1].revision.as_deref(), Some("new"));
        assert_eq!(directives[1].name, "compile-flags");
        assert_eq!(directives[1].value, "-Znext-solver --cfg x");
        assert_eq!(directives[2].revision.as_deref(), Some("old"));
        assert_eq!(directives[2].name, "check-pass");
    }

    /// Catches `//@ edition:2021` (no space) and `//@ ignore-windows reason` (no colon) being misread.
    #[test]
    fn the_colon_and_the_space_are_both_optional() {
        let directives = parse("//@ edition:2021\n//@ ignore-windows no fork there\n// @ not-one\n");
        assert_eq!(directives.len(), 2);
        assert_eq!((directives[0].name.as_str(), directives[0].value.as_str()), ("edition", "2021"));
        assert_eq!(directives[1].name, "ignore-windows");
    }
}
