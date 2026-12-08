//! Enough JSON to read one diagnostic line and say where two of them first differ.

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// The number's own text: nothing here calculates with it.
    Number(String),
    /// The text with the common escapes read; a `\u` escape is kept as written.
    Text(String),
    List(Vec<Self>),
    Object(Vec<(String, Self)>),
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn skip_space(&mut self) {
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }

    fn expect(&mut self, word: &str) -> Option<()> {
        let matches = self.bytes[self.at..].starts_with(word.as_bytes());
        if !matches {
            return None;
        }
        self.at += word.len();
        Some(())
    }

    fn text(&mut self) -> Option<String> {
        self.expect("\"")?;
        let mut text = Vec::new();
        loop {
            let byte = *self.bytes.get(self.at)?;
            self.at += 1;
            match byte {
                b'"' => break,
                b'\\' => {
                    let escaped = *self.bytes.get(self.at)?;
                    self.at += 1;
                    match escaped {
                        b'n' => text.push(b'\n'),
                        b't' => text.push(b'\t'),
                        b'r' => text.push(b'\r'),
                        b'u' => text.extend_from_slice(b"\\u"),
                        other => text.push(other),
                    }
                }
                other => text.push(other),
            }
        }
        Some(String::from_utf8_lossy(&text).into_owned())
    }

    fn value(&mut self) -> Option<Json> {
        self.skip_space();
        let value = match *self.bytes.get(self.at)? {
            b'n' => {
                self.expect("null")?;
                Json::Null
            }
            b't' => {
                self.expect("true")?;
                Json::Bool(true)
            }
            b'f' => {
                self.expect("false")?;
                Json::Bool(false)
            }
            b'"' => Json::Text(self.text()?),
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_space();
                    if self.expect("]").is_some() {
                        break;
                    }
                    items.push(self.value()?);
                    self.skip_space();
                    let _ = self.expect(",");
                }
                Json::List(items)
            }
            b'{' => {
                self.at += 1;
                let mut fields = Vec::new();
                loop {
                    self.skip_space();
                    if self.expect("}").is_some() {
                        break;
                    }
                    let name = self.text()?;
                    self.skip_space();
                    self.expect(":")?;
                    fields.push((name, self.value()?));
                    self.skip_space();
                    let _ = self.expect(",");
                }
                Json::Object(fields)
            }
            _ => {
                let start = self.at;
                while self.bytes.get(self.at).is_some_and(|byte| byte.is_ascii_digit() || b"+-.eE".contains(byte)) {
                    self.at += 1;
                }
                if self.at == start {
                    return None;
                }
                Json::Number(String::from_utf8_lossy(&self.bytes[start..self.at]).into_owned())
            }
        };
        Some(value)
    }
}

/// Reads one JSON value that fills the whole line, or nothing when the line is not JSON.
pub fn parse(line: &str) -> Option<Json> {
    let mut reader = Reader { bytes: line.as_bytes(), at: 0 };
    let value = reader.value()?;
    reader.skip_space();
    (reader.at == line.len()).then_some(value)
}

impl Json {
    pub fn field(&self, name: &str) -> Option<&Self> {
        match self {
            Self::Object(fields) => fields.iter().find(|(field, _)| field == name).map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }
}

/// The path of field names to the first place two values differ, list positions left out
/// (`children.spans.text`), or nothing when they are equal.
pub fn first_difference(left: &Json, right: &Json) -> Option<String> {
    match (left, right) {
        (Json::Object(left_fields), Json::Object(right_fields)) => {
            for (name, left_value) in left_fields {
                let Some(right_value) = right.field(name) else {
                    return Some(name.clone());
                };
                if let Some(deeper) = first_difference(left_value, right_value) {
                    let path = if deeper.is_empty() {
                        name.clone()
                    } else {
                        format!("{name}.{deeper}")
                    };
                    return Some(path);
                }
            }
            (left_fields.len() != right_fields.len()).then(String::new)
        }
        (Json::List(left_items), Json::List(right_items)) => {
            for (left_item, right_item) in left_items.iter().zip(right_items) {
                if let Some(deeper) = first_difference(left_item, right_item) {
                    return Some(deeper);
                }
            }
            (left_items.len() != right_items.len()).then(|| "length".to_string())
        }
        _ => (left != right).then(String::new),
    }
}

/// A value as a short text, for a result line: a text as it is, an object by its `message`.
fn described(value: &Json) -> String {
    match value {
        Json::Null => "null".to_string(),
        Json::Bool(value) => value.to_string(),
        Json::Number(text) | Json::Text(text) => text.clone(),
        Json::List(_) => "[...]".to_string(),
        Json::Object(_) => value.field("message").and_then(Json::as_text).unwrap_or("{...}").to_string(),
    }
}

/// What each side has at the first place two values differ (`absent` for the side that has nothing
/// there), or nothing when they are equal. The place is the one `first_difference` names.
pub fn values_at_first_difference(left: &Json, right: &Json) -> Option<(String, String)> {
    const ABSENT: &str = "absent";
    match (left, right) {
        (Json::Object(left_fields), Json::Object(right_fields)) => {
            for (name, left_value) in left_fields {
                let Some(right_value) = right.field(name) else {
                    return Some((described(left_value), ABSENT.to_string()));
                };
                if let Some(deeper) = values_at_first_difference(left_value, right_value) {
                    return Some(deeper);
                }
            }
            let only_right = right_fields.iter().find(|(name, _)| left.field(name).is_none());
            only_right.map(|(_, value)| (ABSENT.to_string(), described(value)))
        }
        (Json::List(left_items), Json::List(right_items)) => {
            for (left_item, right_item) in left_items.iter().zip(right_items) {
                if let Some(deeper) = values_at_first_difference(left_item, right_item) {
                    return Some(deeper);
                }
            }
            let shared = left_items.len().min(right_items.len());
            match (left_items.get(shared), right_items.get(shared)) {
                (Some(item), _) => Some((described(item), ABSENT.to_string())),
                (_, Some(item)) => Some((ABSENT.to_string(), described(item))),
                (None, None) => None,
            }
        }
        _ => (left != right).then(|| (described(left), described(right))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    /// Catches an escaped quote ending a text early, which would make every diagnostic that quotes
    /// source unreadable and so "not JSON".
    #[test]
    fn escapes_do_not_end_a_text() {
        let value = parse(r#"{"message":"a \"b\" c","spans":[{"text":[],"n":12}],"code":null}"#).unwrap();
        assert_eq!(value.field("message").and_then(Json::as_text), Some("a \"b\" c"));
        assert!(parse("error: not json").is_none());
    }

    /// Catches the difference being reported at the wrong depth: the cause table groups by this path.
    #[test]
    fn the_first_difference_is_named_by_its_path() {
        let left = parse(r#"{"message":"m","children":[{"spans":[{"file_name":"a","text":["x"]}]}]}"#).unwrap();
        let right = parse(r#"{"message":"m","children":[{"spans":[{"file_name":"a","text":[]}]}]}"#).unwrap();
        assert_eq!(first_difference(&left, &right).as_deref(), Some("children.spans.text.length"));
        assert_eq!(first_difference(&left, &left), None);
    }

    /// Catches a cause that is told only by what a note says (a path, a file that was not found) being
    /// counted with every other difference in a note: the table matches on these two texts.
    #[test]
    fn the_values_at_the_first_difference_are_given() {
        let left = parse(r#"{"message":"m","children":[{"message":"written to a"},{"message":"byte 193"}]}"#).unwrap();
        let right = parse(r#"{"message":"m","children":[{"message":"written to b"}]}"#).unwrap();
        let shorter = parse(r#"{"message":"m","children":[{"message":"written to a"}]}"#).unwrap();
        assert_eq!(
            values_at_first_difference(&left, &right),
            Some(("written to a".to_string(), "written to b".to_string()))
        );
        assert_eq!(values_at_first_difference(&left, &shorter), Some(("byte 193".to_string(), "absent".to_string())));
        assert_eq!(values_at_first_difference(&left, &left), None);
    }
}
