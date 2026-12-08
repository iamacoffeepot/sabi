//! Minimal JSON parser for `wasm_rustc.build_graph.v1` files.
//!
//! Kept self-contained so `wasm-rustc-pipe` stays free of external crate dependencies.

use std::fmt;
use std::str;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(String),
    Text(String),
    List(Vec<Self>),
    Object(Vec<(String, Self)>),
}

impl Value {
    pub fn as_object(&self) -> Option<&[(String, Self)]> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(flag) => Some(*flag),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Self> {
        self.as_object()?.iter().rev().find(|(name, _)| name == key).map(|(_, value)| value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub offset: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JSON syntax error at byte {}: {}", self.offset, self.message)
    }
}

/// Parses one JSON document.
pub fn parse(input: &str) -> Result<Value, ParseError> {
    let mut reader = Reader { bytes: input.as_bytes(), at: 0 };
    reader.skip_space();
    let value = reader.value()?;
    reader.skip_space();
    if reader.at != reader.bytes.len() {
        return Err(reader.err("trailing characters after JSON document"));
    }
    Ok(value)
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn err(&self, message: impl Into<String>) -> ParseError {
        ParseError { offset: self.at, message: message.into() }
    }

    fn skip_space(&mut self) {
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn next_byte(&mut self) -> Result<u8, ParseError> {
        let byte = self.peek().ok_or_else(|| self.err("unexpected end of input"))?;
        self.at += 1;
        Ok(byte)
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<(), ParseError> {
        if self.bytes.get(self.at..self.at + expected.len()) == Some(expected) {
            self.at += expected.len();
            Ok(())
        } else {
            Err(self.err(format!("expected `{}`", String::from_utf8_lossy(expected))))
        }
    }

    fn value(&mut self) -> Result<Value, ParseError> {
        self.skip_space();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.list(),
            Some(b'"') => self.string().map(Value::Text),
            Some(b't') => {
                self.expect_bytes(b"true")?;
                Ok(Value::Bool(true))
            }
            Some(b'f') => {
                self.expect_bytes(b"false")?;
                Ok(Value::Bool(false))
            }
            Some(b'n') => {
                self.expect_bytes(b"null")?;
                Ok(Value::Null)
            }
            Some(byte) if byte == b'-' || byte.is_ascii_digit() => self.number(),
            Some(other) => Err(self.err(format!("unexpected byte `{}`", other as char))),
            None => Err(self.err("unexpected end of input")),
        }
    }

    fn object(&mut self) -> Result<Value, ParseError> {
        self.at += 1;
        let mut entries = Vec::new();
        self.skip_space();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(Value::Object(entries));
        }
        loop {
            self.skip_space();
            if self.peek() != Some(b'"') {
                return Err(self.err("expected string key in object"));
            }
            let key = self.string()?;
            self.skip_space();
            if self.next_byte()? != b':' {
                return Err(self.err("expected `:` after object key"));
            }
            let value = self.value()?;
            entries.push((key, value));
            self.skip_space();
            match self.next_byte()? {
                b',' => {}
                b'}' => return Ok(Value::Object(entries)),
                _ => return Err(self.err("expected `,` or `}` in object")),
            }
        }
    }

    fn list(&mut self) -> Result<Value, ParseError> {
        self.at += 1;
        let mut items = Vec::new();
        self.skip_space();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(Value::List(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_space();
            match self.next_byte()? {
                b',' => {}
                b']' => return Ok(Value::List(items)),
                _ => return Err(self.err("expected `,` or `]` in array")),
            }
        }
    }

    fn string(&mut self) -> Result<String, ParseError> {
        self.at += 1;
        let mut out = String::new();
        let mut chunk_start = self.at;
        while let Some(byte) = self.peek() {
            match byte {
                b'"' => {
                    let tail = str::from_utf8(&self.bytes[chunk_start..self.at])
                        .map_err(|_| self.err("invalid UTF-8 in string"))?;
                    out.push_str(tail);
                    self.at += 1;
                    return Ok(out);
                }
                b'\\' => {
                    let head = str::from_utf8(&self.bytes[chunk_start..self.at])
                        .map_err(|_| self.err("invalid UTF-8 in string"))?;
                    out.push_str(head);
                    self.at += 1;
                    let esc = self.next_byte()?;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.hex_u16()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                self.expect_bytes(b"\\u")?;
                                let low = self.hex_u16()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(self.err("invalid UTF-16 surrogate pair"));
                                }
                                let combined =
                                    0x1_0000 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                                let ch = char::from_u32(combined).ok_or_else(|| self.err("invalid Unicode scalar"))?;
                                out.push(ch);
                            } else {
                                let ch = char::from_u32(u32::from(code))
                                    .ok_or_else(|| self.err("invalid Unicode scalar"))?;
                                out.push(ch);
                            }
                        }
                        other => return Err(self.err(format!("invalid escape `\\{}`", other as char))),
                    }
                    chunk_start = self.at;
                }
                0x00..=0x1F => return Err(self.err("unescaped control character in string")),
                _ => self.at += 1,
            }
        }
        Err(self.err("unterminated string"))
    }

    fn hex_u16(&mut self) -> Result<u16, ParseError> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self.next_byte()?;
            let digit = match byte {
                b'0'..=b'9' => u16::from(byte - b'0'),
                b'a'..=b'f' => u16::from(byte - b'a' + 10),
                b'A'..=b'F' => u16::from(byte - b'A' + 10),
                _ => return Err(self.err("expected hexadecimal digit in \\u escape")),
            };
            value = (value << 4) | digit;
        }
        Ok(value)
    }

    fn number(&mut self) -> Result<Value, ParseError> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        let digits_start = self.at;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.at += 1;
        }
        if self.at == digits_start {
            return Err(self.err("expected digit in number"));
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            let frac_start = self.at;
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                self.at += 1;
            }
            if self.at == frac_start {
                return Err(self.err("expected digit after decimal point"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            let exp_start = self.at;
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                self.at += 1;
            }
            if self.at == exp_start {
                return Err(self.err("expected digit in exponent"));
            }
        }
        let text = str::from_utf8(&self.bytes[start..self.at]).map_err(|_| self.err("invalid UTF-8 in number"))?;
        Ok(Value::Number(text.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_escapes_and_multiline_strings() {
        let raw = r#"{"desc": "line1\nline2\t\"quoted\"\\end\u0021\uD83D\uDE00", "ok": true, "n": 42}"#;
        let doc = parse(raw).expect("valid json");
        assert_eq!(doc.get("desc").and_then(Value::as_str), Some("line1\nline2\t\"quoted\"\\end!\u{1F600}"));
        assert_eq!(doc.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(doc.get("n"), Some(&Value::Number("42".to_string())));
    }
}
