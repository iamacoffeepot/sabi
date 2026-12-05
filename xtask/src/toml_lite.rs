//! Minimal TOML reader for flat `[section]` tables used by `upstreams.toml` and patch sidecars.

use std::collections::BTreeMap;

/// Parsed `[section]` tables mapping key names to string values or string lists.
pub type Sections = BTreeMap<String, BTreeMap<String, Value>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Text(String),
    List(Vec<String>),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text.as_str()),
            Self::List(_) => None,
        }
    }

    #[cfg(test)]
    pub fn as_list(&self) -> Option<&[String]> {
        match self {
            Self::List(items) => Some(items.as_slice()),
            Self::Text(_) => None,
        }
    }
}

/// Parses a subset of TOML supporting `[section]`, `key = "string"`, and `key = ["a", "b"]`
/// (single-line or multi-line string arrays).
pub fn parse(source: &str) -> Result<Sections, String> {
    let mut sections: Sections = BTreeMap::new();
    let mut current = String::new();
    let mut lines = source.lines().enumerate();

    while let Some((index, raw_line)) = lines.next() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            if header.starts_with('[') {
                // Skip array-of-tables headers (`[[...]]`) gracefully when scanning sidecars.
                header.trim_matches(|ch| ch == '[' || ch == ']').trim().clone_into(&mut current);
                continue;
            }
            header.trim().clone_into(&mut current);
            sections.entry(current.clone()).or_default();
            continue;
        }
        let Some((raw_key, raw_value)) = line.split_once('=') else {
            return Err(format!("line {}: expected `key = value`, got `{line}`", index + 1));
        };
        let key = raw_key.trim().to_owned();
        let value_text = raw_value.trim();

        let value = if value_text.starts_with('"') {
            Value::Text(parse_quoted(value_text, index + 1)?)
        } else if value_text.starts_with('[') {
            let mut combined = value_text.to_owned();
            while !combined.trim_end().ends_with(']') {
                let Some((_, next_line)) = lines.next() else {
                    return Err(format!("line {}: unterminated array for `{key}`", index + 1));
                };
                combined.push(' ');
                combined.push_str(strip_comment(next_line).trim());
            }
            Value::List(parse_string_list(&combined, index + 1)?)
        } else {
            Value::Text(value_text.to_owned())
        };

        sections.entry(current.clone()).or_default().insert(key, value);
    }

    Ok(sections)
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (byte_index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..byte_index],
            _ => {}
        }
    }
    line
}

fn parse_quoted(text: &str, line_number: usize) -> Result<String, String> {
    let inner = text
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .ok_or_else(|| format!("line {line_number}: expected quoted string, got `{text}`"))?;

    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => return Err(format!("line {line_number}: trailing backslash in string")),
        }
    }
    Ok(out)
}

fn parse_string_list(text: &str, line_number: usize) -> Result<Vec<String>, String> {
    let inner = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or_else(|| format!("line {line_number}: malformed array `{text}`"))?
        .trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }

    let mut items = Vec::new();
    let mut start = None;
    let mut escaped = false;
    for (index, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && start.is_some() {
            escaped = true;
            continue;
        }
        if ch == '"' {
            if let Some(open) = start.take() {
                items.push(parse_quoted(&inner[open..=index], line_number)?);
            } else {
                start = Some(index);
            }
        }
    }
    if start.is_some() {
        return Err(format!("line {line_number}: unterminated string in array"));
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::{Value, parse};

    #[test]
    fn parses_sections_strings_and_multiline_lists() {
        let doc = r#"
# comment
[rust]
url = "https://example.invalid/rust.git" # inline
files = [
    "compiler/a.rs",
    "compiler/b.rs",
]
"#;
        let sections = parse(doc).expect("valid TOML");
        let rust = sections.get("rust").expect("rust section");
        assert_eq!(rust.get("url").and_then(Value::as_str), Some("https://example.invalid/rust.git"));
        assert_eq!(
            rust.get("files").and_then(Value::as_list),
            Some(["compiler/a.rs".to_owned(), "compiler/b.rs".to_owned()].as_slice())
        );
    }
}
