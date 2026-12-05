//! Linker messages as rustc diagnostics in the `--error-format=json` form.
//!
//! Native rustc reports a failed link as one error, `linking with `rust-lld` failed: exit status:
//! 1`, with the command line and the linker's standard error as notes. There is no process here,
//! so no exit status and no command line of host paths: the error names the linker and carries its
//! message as the one note. The JSON shape and the rendering are rustc's.
//!
//! A link that succeeds while the linker warns is one diagnostic of the lint `linker_messages`,
//! `linker stderr: ` and then everything the linker printed, as native rustc reports it.

/// The diagnostic for a link the linker refused.
pub fn link_failed(linker_message: &str) -> String {
    let message = "linking with `wild` failed";
    let note = linker_message.trim_end();

    let mut rendered = format!("error: {message}\n  |\n");
    for (index, line) in note.lines().enumerate() {
        // rustc aligns the lines after the first under the first one's text.
        let lead = if index == 0 { "  = note: " } else { "          " };
        rendered.push_str(lead);
        rendered.push_str(line);
        rendered.push('\n');
    }
    rendered.push('\n');

    diagnostic("error", message, "null", &[Note::plain(note).json], &rendered)
}

/// The linker's part of a failed link's note when native libraries the link names were not found: one line a
/// name, in the reference linker's words (`rust-lld: error: unable to find library -l<name>`), in the order given.
pub fn libraries_not_found(names: &[String]) -> String {
    let lines: Vec<String> = names.iter().map(|name| format!("unable to find library -l{name}")).collect();
    lines.join("\n")
}

/// What the linker printed, as rustc hands a linker's standard error to the `linker_messages`
/// lint: each message after the linker's name without the word `warning`, and an empty line
/// after a message of several lines when another follows, which is how `rust-lld` separates them.
pub fn linker_stderr(warnings: &[String]) -> String {
    let mut text = String::new();
    let mut after_several_lines = false;
    for warning in warnings {
        if !text.is_empty() {
            text.push_str(if after_several_lines { "\n\n" } else { "\n" });
        }
        let warning = warning.trim_end();
        text.push_str("wild: ");
        text.push_str(warning);
        after_several_lines = warning.contains('\n');
    }
    text
}

/// The `linker_messages` diagnostic for a link that succeeded with messages, at the level and
/// with the notes the lint has (`lint::LinkerMessages`).
pub fn linker_messages(linker_stderr: &str, is_error: bool, notes: &[Note]) -> String {
    let level = if is_error { "error" } else { "warning" };
    let message = format!("linker stderr: {linker_stderr}");

    // rustc aligns the lines after the first under the first one's text.
    let lead = " ".repeat(level.len() + 2);
    let mut rendered = String::new();
    for (index, line) in message.lines().enumerate() {
        rendered.push_str(if index == 0 { level } else { &lead });
        rendered.push_str(if index == 0 { ": " } else { "" });
        rendered.push_str(line);
        rendered.push('\n');
    }
    rendered.push_str("  |\n");
    for note in notes {
        rendered.push_str(&note.rendered);
    }
    rendered.push('\n');

    let children: Vec<String> = notes.iter().map(|note| note.json.clone()).collect();
    diagnostic(level, &message, r#"{"code":"linker_messages","explanation":null}"#, &children, &rendered)
}

/// One child of a diagnostic: the JSON object rustc writes for it, and its lines in the rendered text.
pub struct Note {
    json: String,
    rendered: String,
}

impl Note {
    /// A note with no span, rendered `= note: <text>` under the diagnostic.
    pub fn plain(text: &str) -> Self {
        let json = format!(
            r#"{{"message":{},"code":null,"level":"note","spans":[],"children":[],"rendered":null}}"#,
            json_string(text)
        );
        Self { json, rendered: format!("  = note: {text}\n") }
    }

    /// A child as analyse wrote it (`LinkerLint.notes`): one JSON object exactly as rustc writes a child, kept as
    /// given. Its rendered lines are read from it: a child with no span is `= <level>: <message>`; one with a span
    /// is `<level>: <message>` and `--> <file>:<line>:<column>`, without the source line rustc shows under it,
    /// which a link input does not carry (README, "Known gaps"). A child that is not such an object is refused.
    pub fn given(json: &str) -> Result<Self, String> {
        let refused = || format!("a linker lint's note is not a diagnostic child: {json}");
        let message = string_field(json, "message").ok_or_else(refused)?;
        let level = string_field(json, "level").ok_or_else(refused)?;
        let spanless = json.contains(r#""spans":[]"#);
        let rendered = if spanless {
            format!("  = {level}: {message}\n")
        } else {
            let file = string_field(json, "file_name").ok_or_else(refused)?;
            let line = number_field(json, "line_start").ok_or_else(refused)?;
            let column = number_field(json, "column_start").ok_or_else(refused)?;
            format!("{level}: {message}\n --> {file}:{line}:{column}\n")
        };
        Ok(Self { json: json.to_owned(), rendered })
    }
}

/// The first string value under `"<key>":` in a JSON text rustc wrote, unescaped. rustc writes a child's own
/// `message` and `level` before its spans and children, and a span's `file_name` first among its fields, so the
/// first occurrence is the one wanted.
fn string_field(json: &str, key: &str) -> Option<String> {
    let start = json.find(&format!("\"{key}\":\""))? + key.len() + 4;
    let mut value = String::new();
    let mut characters = json[start..].chars();
    loop {
        match characters.next()? {
            '"' => return Some(value),
            '\\' => match characters.next()? {
                'n' => value.push('\n'),
                'r' => value.push('\r'),
                't' => value.push('\t'),
                'b' => value.push('\u{08}'),
                'f' => value.push('\u{0c}'),
                'u' => {
                    let hex: String = characters.by_ref().take(4).collect();
                    value.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                other => value.push(other),
            },
            other => value.push(other),
        }
    }
}

/// The first unsigned number under `"<key>":` in a JSON text.
fn number_field(json: &str, key: &str) -> Option<u64> {
    let start = json.find(&format!("\"{key}\":"))? + key.len() + 3;
    let digits: String = json[start..].chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// One diagnostic as rustc writes it under `--error-format=json`, with its children as JSON objects. `code` is
/// JSON.
fn diagnostic(level: &str, message: &str, code: &str, children: &[String], rendered: &str) -> String {
    format!(
        r#"{{"$message_type":"diagnostic","message":{},"code":{code},"level":"{level}","spans":[],"children":[{}],"rendered":{}}}"#,
        json_string(message),
        children.join(","),
        json_string(rendered)
    )
}

/// A JSON string literal, escaped as `serde_json` (and so rustc) escapes one.
fn json_string(text: &str) -> String {
    let mut literal = String::with_capacity(text.len() + 2);
    literal.push('"');
    for character in text.chars() {
        match character {
            '"' => literal.push_str("\\\""),
            '\\' => literal.push_str("\\\\"),
            '\n' => literal.push_str("\\n"),
            '\r' => literal.push_str("\\r"),
            '\t' => literal.push_str("\\t"),
            '\u{08}' => literal.push_str("\\b"),
            '\u{0c}' => literal.push_str("\\f"),
            control if (control as u32) < 0x20 => literal.push_str(&format!("\\u{:04x}", control as u32)),
            other => literal.push(other),
        }
    }
    literal.push('"');
    literal
}
